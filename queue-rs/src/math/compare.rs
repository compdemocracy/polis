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
//! it (the count of distinct groups, read the same way on both sides, because
//! group ids are lineage ids and an emptied group is dropped), and
//! the comments chosen for representativeness and for consensus with their
//! order, their direction and their counts. Floats within the tolerance: the
//! PCA's centre and components (matched by comment, never by position), the
//! base cluster and group centres (of the clusters whose participants are the
//! same), and the representativeness and consensus statistics.
//!
//! **The tolerances** are the ones the Clojure engine's retirement used, as
//! `|rust - python| <= abs + rel * |python|` ([`Tolerance`]):
//! - [`GEOMETRY`], 1e-6 and 1%, for the PCA's components and the base cluster
//!   and group centres: the defaults of `StepComparer`
//!   (`delphi/polismath/replay/stepcompare.py`, `abs_tolerance` and
//!   `rel_tolerance`) and the stage comparer's bound for the PCA and the
//!   clusters (`delphi/polismath/replay/stagecompare.py`, `GEOM` in
//!   `KEY_TOLERANCE`). They come out of iterations whose steps can differ.
//! - [`COUNTED`], 1e-6 and 0.01%, for the PCA's centre, the representativeness
//!   statistics and the consensus statistics: the stage comparer's `TIGHT`,
//!   which `KEY_TOLERANCE` gives to the vote matrix, the representativeness and
//!   the consensus because they are functions of integers. At 1% a mean over a
//!   thousand votes could be several votes short and still pass.
//!
//! Neither of `StepComparer`'s two allowances is used: a component of the
//! opposite sign is a difference here (both engines start from the same stored
//! components, so a flip would be a real one), and no share of outliers is let
//! through. The crate's recorded tests hold projections to `1e-6 + 1e-4 * max`;
//! that bound is for a chain replayed beside its own recording and is not used
//! here. The line carries the largest difference itself, so a tighter reading
//! needs no new code.
//!
//! **By value, never by bits**: the document went through `jsonb`, which keeps
//! no negative zero. **The axis**: the document's centres are read back to the
//! engine's axis by the library's one function
//! (`polis_pca_kmeans::axis::restore_axis`, through `seed_from_document`, the
//! same reading that seeds a chain); no sign is stated here.
//!
//! **The reasons** ([`Reason`]). A reason excuses only what it can cause, for
//! only as long as it can cause it, and only through the chain whose stored
//! facts gave it ([`Reason::covers`]): the PCA never reads the k-means, so
//! nothing the k-means chain did excuses a PCA component or an order. "Window"
//! is the update and the four before it, of the chain's own updates
//! (`smoother::GROUP_K_BUFFER`). "K-means fields" are the base clusters and
//! their centres, k, the groups and their centres.
//!
//! | reason | holds when | covers, by the PCA chain's facts | covers, by the k-means chain's facts |
//! |---|---|---|---|
//! | `seeded` | a chain started in the window from Python's document (no class); a seed completed after updates passed over only at its own update | PCA components, k-means fields | k-means fields |
//! | `reseeded_rebuilt`, `reseeded_parted` | the same, seeded again, by its class | the same | the same |
//! | `row_order` | the PCA result's `row_order` fact is `differs` in the window | row order, base clusters, k, groups | nothing |
//! | `skipped_updates` | the chain passed over Python updates in the window | column and row orders, PCA components, k-means fields; the in-conversation set while it can move | k-means fields; the in-conversation set while it can move |
//! | `skipped_updates` | a new PCA chain's `pca_start` is older than the update before it | PCA components, k-means fields | nothing |
//! | `skipped_since_seed` | the chain passed over an update at any time since its seed, and a field it covers still differs | column order; the in-conversation set while it can move | the in-conversation set while it can move |
//! | `restart_small_conversation` | seeded again as rebuilt in the window, and the new k-means chain's first in-conversation set had at most 15 participants | nothing | the in-conversation set, base clusters |
//! | `consensus_tie` | the consensus lists hold the same comments with the same counts, in another order among entries of exactly equal rank | consensus, by the comparison itself | |
//! | `history_incomplete` | the chain's carried history is not whole (the result it was carried from was stored before histories were carried, or its history did not parse or carried a mark), so its seed, its updates passed over and its first update's facts are not known | everything the reasons above cover by the PCA chain, the in-conversation set included | everything the reasons above cover by the k-means chain, the in-conversation set included |
//! | `alternatives_unseeded` | the k-means chain's first job completed a seed after updates passed over (`Manifest::completes_a_seed`), or did not start cold with Python at the conversation's first update (any other start takes Python's document of a warm state, `jobs::math::observe::RESEEDED_WARM`): at every update of that chain, not only in the window | nothing | k, groups, group centres |
//! | `other_code` | a result the comparison reads, or one its chain descends from since this build's last seed of that chain, was stored by other code (another code digest), or a k-means chain's first job was admitted otherwise than this build admits it (it does not complete the seed after a gap its PCA root completed), or a PCA or k-means job of the chain was bound to continue from a result (its previous result or its PCA start) with a missing update after it: what that code carried is not known, so this build cannot prove there is no gap behind the chain; until this build seeds the chain again | nothing | k, groups, group centres |
//! | `gap_not_found` | the k-means chain started after its PCA chain's first update, and the PCA chain's first job's admission (whether it completed a seed after updates passed over) was not found within the read's bound (`store::root_manifest`): read exactly as `alternatives_unseeded`, at every update of that chain, never as no gap | nothing | k, groups, group centres |
//!
//! **While it can move** ([`in_conv_can_move`]): the chain's first update had
//! fewer than 7 comments, or fewer than 15 participants in conversation. A
//! participant is in conversation from `min(7, comments)` votes on, and a floor
//! fills the set to 15 (`polis_pca_kmeans::kmeans::in_conversation`). Votes only
//! accumulate. So once there are 7 comments and 15 participants in, the
//! threshold is fixed and the floor never acts, and an update passed over
//! cannot change who is in.
//!
//! Why each:
//! - A seed re-runs its own update from Python's result of that update, so the
//!   power iteration and both k-means levels take steps Python did not take;
//!   the smoother's count and the groupings of the k not chosen are not in a
//!   document (`polis_pca_kmeans::seed`). It does give the rows, the columns
//!   and the in-conversation set, so it explains no difference in them; and for
//!   the same reason an older `pca_start`, which is only where the first power
//!   iteration begins, explains none either.
//! - Row order decides how the k-means starts. It moves the PCA's sums only
//!   within the tolerance.
//! - An update passed over: Python stepped and the chain did not. Two of its
//!   effects do not fade: Python's column order is the order of its separate
//!   updates, and, while the set can move, its in-conversation set keeps
//!   whoever an update admitted. They stay until the chain is seeded again,
//!   hence `skipped_since_seed`. When both are equal nothing is left of the
//!   update passed over once the window is past, and the reason is not named.
//!   A third effect does not fade either, and no reason excuses it past the
//!   window: Python's k-means starts each update from the one before, so the
//!   base clusters of a chain that went on past such an update stay other
//!   than Python's (a few participants, at every later update, on the public
//!   biodiversity export). So a chain no longer goes on past one: the
//!   admission seeds it again at the next update from Python's finished
//!   result of it (`jobs::math::admission`). That seed's own line says
//!   `reseeded_parted` (or `reseeded_rebuilt`) and `skipped_updates`; the
//!   lines after it are not in a window (below). A chain's facts give
//!   `skipped_updates` past its first update, and `skipped_since_seed`, only
//!   on results stored before that.
//! - After a restart Python has no in-conversation set and rebuilds it from
//!   the threshold and the floor of 15. The floor acts only when fewer than 15
//!   are over the threshold, and then the rebuilt set has at most 15.
//! - A seed after updates passed over is Python's finished result of its
//!   update, stored intact (`jobs::math::admission`): its PCA, base clusters
//!   and grouping at Python's k are Python's own, so the next update starts
//!   from exactly Python's state for them, and nothing in the window is
//!   excused by the seed (its own line says `seed`, see `jobs::math::observe`).
//!   What a document does not hold is still missing: the groupings of the k
//!   not chosen and the smoother's count start cold while Python's stay warm,
//!   and that lasts for no number of updates (the chain's best k can stay
//!   another than Python's for as long as the chain lives). So every line of
//!   such a k-means chain names `alternatives_unseeded`, which explains k,
//!   the groups, their centres and what follows from changed groups (the
//!   representativeness), and nothing else: a `differs` in the PCA, the base
//!   clusters, the in-conversation set or any other field stays unexplained,
//!   and such a line is still judged (`jobs::math::observe`,
//!   `Judged::is_judged`), whatever other reason holds: no reason takes a
//!   whole line's judgment away on such a chain. Nor does an older seed of
//!   the PCA chain above it (a PCA chain seeded before the k-means chain's
//!   gap, still in its window) excuse a k-means field there: the k-means
//!   chain started from Python's own state, so a reason the PCA chain's facts
//!   give covers the PCA chain's own fields only, and a k-means field is
//!   explained through them (`Field::computed_from`). A line where nothing
//!   differs there never says `agrees`: it says `agrees_in_part` and is
//!   judged for the fields no reason covers (`equal_unjudged` when a reason
//!   covers every one).
//! - Every other start of a k-means chain but one, a cold start at the first
//!   update of a source declared to compute it from empty state (whose
//!   k-means computes that update from nothing, as Python's did:
//!   `jobs::math::steps`), re-runs its own update from Python's document of
//!   a running state: a seed again as parted or as rebuilt, a first chain
//!   from a source not so declared (production: at update 0 too), a first
//!   chain begun after Python's first update, a chain seeded
//!   again because its history was not whole (or its job died, or the tick
//!   went down), a k-means chain begun after its PCA chain's first update
//!   (`jobs::math::kmeans_start::KmeansStart`). The same two things are
//!   missing (the groupings of the k not chosen, the smoother's count), and
//!   the best k can move between two values for as long as the chain lives,
//!   so no count of updates ends the split. Its k-means chain names
//!   `alternatives_unseeded` on every line too, read the same way. Because
//!   it ran its update, the reasons of its window (`reseeded_parted` and the
//!   others) cover what they covered before, by either chain's facts.
//! - The consensus rank is `p-success * p-test`; an x86 Python may order
//!   exactly tied entries otherwise (`polis_pca_kmeans::repness`, "No
//!   floating-point sum"). Another comment, or other counts, is never a tie.
//!
//! A difference is explained when a reason that holds covers its field, or
//! when a field it is computed from ([`Field::computed_from`]) differs and is
//! explained. So the representativeness is never excused by itself: from the
//! same groups it is integer counts, and it must be equal from the first update
//! on. The column order decides only between comments of exactly equal rank, so
//! it explains a representativeness difference only when that is all there is
//! ([`Compared::repness_tie`]). The comments, the PCA's centre (a mean of
//! votes) and the consensus statistics depend on no earlier update and nothing
//! excuses them.
//!
//! **What this cannot tell.**
//! - It covers the 15 fields above, not Python's whole document. The comment
//!   priorities, the group votes, the group-aware consensus, the vote counts
//!   and the comment projection and extremity are not in the capture. That the
//!   line agrees does not say that Rust can write the whole document.
//! - A Python restart that loses no in-conversation participant and leaves the
//!   row order is invisible (no marker in the document): Python's smoother and
//!   its groupings of the k not chosen start cold while the chain's stay warm.
//!   A lone `differs` in k and groups, with everything before them equal, is
//!   read with that in mind.
//! - A first computation from empty state cannot be told from the capture:
//!   a row numbered 0 may hold a computation that restored earlier state (a
//!   staged label's second publication promoted to an empty label is
//!   numbered 0 there). So a chain is cold, and its k judged, only where the
//!   daemon was told that its source computes the first update from empty
//!   state, and at which number (`jobs::math::kmeans_start::FirstUpdate`):
//!   the controlled replays. With nothing declared (production) no k-means
//!   chain is cold, and k, the groups and their centres are judged on none.
//! - A k-means assignment decided by the last bit of a distance can go either
//!   way in the two engines (the crate's README names the case). It is a
//!   `differs` in the base clusters or the groups with no reason.
//! - Two effects of another column order are not exact ties in the same lists
//!   and so are a `differs`: which of several equally ranked comments is the
//!   fifth of a consensus list, and which comment is a group's best agree when
//!   one candidate's agreement is above the other groups' and another's is not
//!   (the engine then compares by two measures, and the first one seen can win).
//! - A vote that commits late, with `created` at or below the update's T, can
//!   be in the votes the steps read and not in Python's update. The comments,
//!   the centre or the counts then differ at that update, and nothing stored
//!   says why.
//! - A chain's updates passed over since its seed are the ticks it has no
//!   result for. An import raises the conversation's tick too
//!   (`server/src/workers/import-processor.ts`), so one counts as an update
//!   passed over although Python may have written no document at that tick,
//!   and the chain is seeded again at the next update as after any other.
//!   Nothing deletes results today; once something does, a deleted result
//!   counts as an update passed over.

use crate::math::capture::{Capture, FIELDS};
use polis_pca_kmeans::kmeans::{
    BaseCluster, GroupCluster, IN_CONV_GREEDY_N, IN_CONV_MIN_VOTES, KmeansOutput, Point,
};
use polis_pca_kmeans::repness::{
    Consensus, ConsensusEntry, Group, GroupId, Repness, ServedEntry, Side, unfold_groups,
};
use polis_pca_kmeans::{PcaOutput, Pid, Seed, Tid, row_order_agrees, seed_from_document};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// `|rust - python| <= abs + rel * |python|`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    pub abs: f64,
    pub rel: f64,
}

/// `StepComparer`'s defaults, and `stagecompare.py`'s `GEOM`.
pub const GEOMETRY: Tolerance = Tolerance {
    abs: 1e-6,
    rel: 1e-2,
};
/// `stagecompare.py`'s `TIGHT`: what is a function of integers.
pub const COUNTED: Tolerance = Tolerance {
    abs: 1e-6,
    rel: 1e-4,
};

impl Tolerance {
    /// Never for a value that is not a finite number.
    fn holds(self, rust: f64, python: f64) -> bool {
        (rust - python).abs() <= self.abs + self.rel * python.abs() && python.is_finite()
    }
}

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

    /// The tolerance a float field is compared within (the line then carries
    /// its largest difference too); none for a field compared exactly.
    pub fn tolerance(self) -> Option<Tolerance> {
        match self {
            Self::PcaComps | Self::BaseCenters | Self::GroupCenters => Some(GEOMETRY),
            Self::PcaCenter | Self::RepnessStats | Self::ConsensusStats => Some(COUNTED),
            Self::Comments
            | Self::ColumnOrder
            | Self::RowOrder
            | Self::InConv
            | Self::BaseClusters
            | Self::K
            | Self::Groups
            | Self::Repness
            | Self::Consensus => None,
        }
    }

    /// The compared fields this one is computed from: a difference in one of
    /// them that is explained explains this one too. (The representativeness
    /// is computed from the column order too, which can change it only among
    /// equal ranks: see `unexplained`.)
    pub fn computed_from(self) -> &'static [Field] {
        match self {
            Self::BaseClusters => &[Self::InConv, Self::RowOrder, Self::PcaComps],
            Self::BaseCenters | Self::GroupCenters => &[Self::PcaComps],
            Self::K => &[Self::BaseClusters],
            Self::Groups => &[Self::K, Self::BaseClusters],
            Self::Repness => &[Self::Groups],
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
/// table, which a test holds).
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
    HistoryIncomplete,
    AlternativesUnseeded,
    GapNotFound,
    OtherCode,
}

impl Reason {
    pub const ALL: [Reason; 12] = [
        Self::Seeded,
        Self::ReseededRebuilt,
        Self::ReseededParted,
        Self::RowOrder,
        Self::SkippedUpdates,
        Self::SkippedSinceSeed,
        Self::RestartSmallConversation,
        Self::ConsensusTie,
        Self::HistoryIncomplete,
        Self::AlternativesUnseeded,
        Self::GapNotFound,
        Self::OtherCode,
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
            Self::HistoryIncomplete => "history_incomplete",
            Self::AlternativesUnseeded => "alternatives_unseeded",
            Self::GapNotFound => "gap_not_found",
            Self::OtherCode => "other_code",
        }
    }

    /// The fields the reason can change by itself when the stored facts of
    /// `chain` give it. `in_conv_can_move` is the function of that name.
    pub fn covers(self, chain: Chain, in_conv_can_move: bool) -> BTreeSet<Field> {
        let pca = chain == Chain::Pca;
        let mut fields = BTreeSet::new();
        match self {
            Self::Seeded | Self::ReseededRebuilt | Self::ReseededParted => {
                fields.extend(KMEANS_FIELDS);
                if pca {
                    fields.insert(Field::PcaComps);
                }
            }
            Self::RowOrder => {
                if pca {
                    fields.extend([
                        Field::RowOrder,
                        Field::BaseClusters,
                        Field::K,
                        Field::Groups,
                    ]);
                }
            }
            Self::SkippedUpdates => {
                fields.extend(KMEANS_FIELDS);
                if pca {
                    fields.extend([Field::ColumnOrder, Field::RowOrder, Field::PcaComps]);
                }
                if in_conv_can_move {
                    fields.insert(Field::InConv);
                }
            }
            Self::SkippedSinceSeed => {
                if pca {
                    fields.insert(Field::ColumnOrder);
                }
                if in_conv_can_move {
                    fields.insert(Field::InConv);
                }
            }
            Self::RestartSmallConversation => {
                if !pca {
                    fields.extend([Field::InConv, Field::BaseClusters]);
                }
            }
            // Seen by the comparison, not in a chain's facts.
            Self::ConsensusTie => {
                fields.insert(Field::Consensus);
            }
            // What the chain did before is not known: whatever any reason
            // given by its facts could cover, as if the set could move.
            Self::HistoryIncomplete => {
                for reason in [
                    Self::Seeded,
                    Self::RowOrder,
                    Self::SkippedUpdates,
                    Self::SkippedSinceSeed,
                    Self::RestartSmallConversation,
                ] {
                    fields.extend(reason.covers(chain, true));
                }
            }
            // The k not chosen and the smoother's count, which the seed did
            // not restore: what k-means chooses from them. A gap not found
            // within the read's bound is read as one, and so is a chain
            // other code wrote to, which may have carried one.
            Self::AlternativesUnseeded | Self::GapNotFound | Self::OtherCode => {
                if !pca {
                    fields.extend([Field::K, Field::Groups, Field::GroupCenters]);
                }
            }
        }
        fields
    }
}

/// The chain whose stored facts give a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chain {
    Pca,
    Kmeans,
}

/// What the k-means computes besides the in-conversation set.
pub const KMEANS_FIELDS: [Field; 5] = [
    Field::BaseClusters,
    Field::BaseCenters,
    Field::K,
    Field::Groups,
    Field::GroupCenters,
];

/// Whether an update passed over can change who is in conversation: the
/// chain's first update had fewer comments than the vote threshold or fewer
/// participants in conversation than the floor (see the module's notes). A
/// number that is not stored is no excuse.
pub fn in_conv_can_move(comments_at_root: Option<i64>, in_conv_at_root: Option<i64>) -> bool {
    let below = |n: Option<i64>, limit: usize| {
        n.and_then(|n| usize::try_from(n).ok())
            .is_some_and(|n| n < limit)
    };
    below(comments_at_root, IN_CONV_MIN_VOTES) || below(in_conv_at_root, IN_CONV_GREEDY_N)
}

/// The reasons that hold for an update, each with the fields it covers there.
pub type Held = BTreeMap<Reason, BTreeSet<Field>>;

/// The differing fields no reason explains: none, and every difference is
/// expected; any, and the update differs. `repness_tie` is the comparison's
/// ([`Compared::repness_tie`]).
pub fn unexplained(differing: &BTreeSet<Field>, held: &Held, repness_tie: bool) -> BTreeSet<Field> {
    fn explained(f: Field, differing: &BTreeSet<Field>, held: &Held, repness_tie: bool) -> bool {
        let by_order = (f == Field::Repness && repness_tie).then_some(Field::ColumnOrder);
        held.values().any(|covered| covered.contains(&f))
            || f.computed_from()
                .iter()
                .copied()
                .chain(by_order)
                .any(|i| differing.contains(&i) && explained(i, differing, held, repness_tie))
    }
    differing
        .iter()
        .copied()
        .filter(|f| !explained(*f, differing, held, repness_tie))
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
    /// The consensus lists differ, and only in the order of entries of exactly
    /// equal rank.
    pub consensus_tie: bool,
    /// The representativeness lists differ, and only among entries of exactly
    /// equal rank: what another column order can change.
    pub repness_tie: bool,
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

impl Outcome {
    /// Whether the field is equal; none when it is a float field and nothing
    /// was there to compare.
    pub fn said(&self, field: Field) -> Option<bool> {
        let nothing = field.tolerance().is_some() && self.equal && self.max_diff.is_none();
        (!nothing).then_some(self.equal)
    }
}

/// Floats compared so far.
struct Floats {
    tolerance: Tolerance,
    outcome: Outcome,
}

impl Floats {
    fn new(tolerance: Tolerance) -> Self {
        Self {
            tolerance,
            outcome: Outcome {
                equal: true,
                max_diff: None,
            },
        }
    }

    fn take(&mut self, rust: f64, python: f64) {
        let diff = (rust - python).abs();
        if !diff.is_finite() {
            self.outcome.equal = false;
            return;
        }
        self.outcome.max_diff = Some(self.outcome.max_diff.map_or(diff, |m| m.max(diff)));
        self.outcome.equal &= self.tolerance.holds(rust, python);
    }

    /// One side has a value the other lacks.
    fn missing(&mut self) {
        self.outcome.equal = false;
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
/// chosen k"): the count of distinct groups, or none when there are none.
fn document_k(groups: &[GroupCluster]) -> Option<usize> {
    let k = groups.iter().map(|g| g.id).collect::<BTreeSet<_>>().len();
    (k > 0).then_some(k)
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
    let (mut center, mut comps) = (Floats::new(COUNTED), Floats::new(GEOMETRY));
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
    (center.outcome, comps.outcome)
}

/// The order of the comments both engines have.
fn common_order(cols: &[Tid], other: &BTreeSet<Tid>) -> Vec<Tid> {
    cols.iter().copied().filter(|t| other.contains(t)).collect()
}

/// Whether two lists of one group differ only among entries of exactly equal
/// rank: the same numbers in the same places, and wherever another comment
/// holds the place, Rust itself ranks the two exactly equal in this group
/// (`rank`). A comment with other counts than Rust's has another rank, so a
/// wrongly kept comment is no tie.
fn tied(mine: &[ServedEntry], theirs: &[ServedEntry], rank: impl Fn(Tid) -> Option<f64>) -> bool {
    let counts = |e: &ServedEntry| (e.repful_for.as_str(), e.n_success, e.n_trials, e.n_agree);
    let floats = |e: &ServedEntry| [e.p_success, e.p_test, e.repness, e.repness_test];
    let comments: BTreeSet<Tid> = theirs.iter().map(|e| e.tid).collect();
    mine.len() == theirs.len()
        && comments.len() == theirs.len()
        && mine.iter().zip(theirs).all(|(r, p)| {
            counts(r) == counts(p)
                && (r.tid == p.tid
                    || (rank(r.tid).is_some_and(|x| rank(p.tid) == Some(x))
                        && floats(r)
                            .into_iter()
                            .zip(floats(p))
                            .all(|(r, p)| COUNTED.holds(r, p))))
        })
}

/// The representativeness lists: whether they are equal, whether they differ
/// only among entries of equal rank, and their statistics.
fn compare_repness(rust: &RustUpdate, python: &PythonUpdate) -> (bool, bool, Outcome) {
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
    let mut tie = equal;
    let mut stats = Floats::new(COUNTED);
    let rows = rust.repness.comment_repness.as_deref().unwrap_or_default();
    for (gid, mine) in &served {
        let Some(theirs) = of_rust.get(gid).and_then(|m| by_members.get(m)) else {
            (equal, tie) = (false, false);
            continue;
        };
        if !mine.iter().map(chosen).eq(theirs.iter().map(chosen)) {
            equal = false;
            tie &= tied(mine, theirs, |tid| {
                rows.iter()
                    .find(|r| r.gid == *gid && r.tid == tid)
                    .map(|r| r.repness)
            });
        }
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
    (equal, !equal && tie, stats.outcome)
}

/// The consensus lists: whether they are equal, whether they differ only in
/// the order of entries of equal rank, and their statistics.
fn compare_consensus(rust: &Consensus, python: &Consensus) -> (bool, bool, Outcome) {
    let (mut equal, mut tie) = (true, true);
    let mut stats = Floats::new(COUNTED);
    let discrete = |e: &ConsensusEntry| (e.tid, e.n_success, e.n_trials);
    let rank = |e: &ConsensusEntry| e.p_success * e.p_test;
    for (mine, theirs) in [
        (&rust.agree, &python.agree),
        (&rust.disagree, &python.disagree),
    ] {
        if !mine.iter().map(discrete).eq(theirs.iter().map(discrete)) {
            equal = false;
            // The same ranks in the same places, and the same comments with the
            // same counts in the list: only their order is another.
            let entries =
                |list: &[ConsensusEntry]| -> BTreeSet<_> { list.iter().map(discrete).collect() };
            tie &= mine.iter().map(rank).eq(theirs.iter().map(rank))
                && entries(mine) == entries(theirs);
        }
        for r in mine {
            for p in theirs.iter().filter(|p| p.tid == r.tid) {
                stats.take(r.p_success, p.p_success);
                stats.take(r.p_test, p.p_test);
            }
        }
    }
    (equal, !equal && tie, stats.outcome)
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
    let (repness, repness_tie, repness_stats) = compare_repness(rust, python);
    exact(Field::Repness, repness);
    let (consensus, consensus_tie, consensus_stats) =
        compare_consensus(&rust.repness.consensus, &python.consensus);
    exact(Field::Consensus, consensus);

    let (center, comps) = compare_pca(&rust.pca, &python.seed.pca);
    let (mut base_centers, mut group_centers) = (Floats::new(GEOMETRY), Floats::new(GEOMETRY));
    base_centers.take_points(&base, &their_base);
    group_centers.take_points(&groups, &their_groups);
    outcomes.extend([
        (Field::PcaCenter, center),
        (Field::PcaComps, comps),
        (Field::BaseCenters, base_centers.outcome),
        (Field::GroupCenters, group_centers.outcome),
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
        repness_tie,
    }
}

#[cfg(test)]
pub(crate) mod tests;
