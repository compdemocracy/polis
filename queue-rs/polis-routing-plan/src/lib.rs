//! The frames adapter for comment routing.
//!
//! The math engine stores one result per conversation (`math_main`). This
//! crate takes the parts of that result that comment routing reads, handed to
//! it as bytes, and turns them into the routing equation's typed input
//! frames: the extremity of each comment, each opinion group's counts, the
//! meta comments and the stored weights. Every frame of one read carries the
//! same source id, made from the row's identity and a SHA-256 of the bytes.
//!
//! `Plan` builds the original stored format from these frames. `PairPlan`
//! builds the second format from a capture with visibility and aggregate
//! counts. Both delegate the draw to the draw crate.
//!
//! The byte-accounted cache (`PlanCache`) is a pure state machine.
//! The caller owns the lock around it, the shared handle
//! each plan lives in, the clock (time arrives as an argument) and any
//! randomness (jitter arrives as a number).
//!
//! The library reads only the bytes and values its caller supplies. It
//! opens no connections and owns no clock, logging or persistent state.

#![forbid(unsafe_code)]

mod cache;
mod decode;
mod identity;
mod limits;
mod measure;
mod neighbours;
mod plan;
mod projection;
mod refusal;
mod reserve;
mod scan;
mod stored;

pub use cache::{
    Arm, Budget, BundleKey, CACHE_FIXED, CachedPlan, ConfigCapture, DEFAULT_CACHE_BYTES,
    ENTRY_OVERHEAD, FENCE_ENTRIES, FENCE_OVERHEAD, Failure, Freed, Freshness, KeyMismatch, Lookup,
    MAX_SHARE_DIVISOR, MetaSource, MissReason, Monotonic, Moved, NEGATIVE_ENTRIES,
    NEGATIVE_OVERHEAD, PlanCache, PlanHandle, Published, RETIRED_BYTES_DIVISOR, RETIRED_ENTRIES,
    RETRY_BASE_NS, RETRY_CAP_NS, Reclaim, Recorded, Rejection, Reservation, SLOT_OVERHEAD,
    SourceKey, WantedKey, retry_delay_ns,
};
pub use identity::{ContentId, RowIdentity, SOURCE_ID_PREFIX, source_id};
pub use limits::{Limit, SourceLimits};
pub use measure::Measure;
pub use neighbours::{
    BuildKind, MAX_NEIGHBOUR_K, NEIGHBOUR_MARGIN, NeighbourBuild, PreviousGraph, RANK_KERNEL_K10,
    Rebuilt, SetKey, build_neighbours, neighbour_build_bytes, pairing, update_neighbours,
};
pub use plan::{
    BuildRefusal, Fallback, MAX_EXCLUDE_META_COMMENTS, MAX_PLAN_CANDIDATES, NeededFrame, PairPlan,
    Plan, PlanDraw, PlanKind, RuleConfig,
};
pub use polis_routing_draw::{
    Column, DivisiveGicParams, MAX_PAIR_BYTES, PAIR_FORMAT, PairDraw, StoredPair, TicketPair,
};
pub use polis_routing_equation::{
    Counts, CurrentGroupFrame, DivisiveGicInputs, EveryoneFrame, GroupId, MetaComments,
    NearbyLimits, NeighbourLists, dilution,
};
pub use projection::{FrameCounts, FrameNeeds, Frames, Projection};
pub use refusal::{Key, SourceRefusal};
pub use reserve::{REVIEWED_RUSTC, ordered_maps_charge, std_bounds_reviewed};
pub use scan::Tally;
pub use stored::{
    MAX_STORED_BYTES, MAX_STORED_RULE_TEXT, STORED_FORMAT, StoredFloor, StoredPlan, StoredRefusal,
};
// Shared types for callers that build plans from the equation's inputs.
pub use polis_routing_equation::{
    Candidates, CommentId, DrawRefusal, Drawn, ParamSet, SourceId, StoredWeight, StoredWeights,
    Unit, stored_weights_1,
};
