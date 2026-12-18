//! Comment routing's draw over given weights, and nothing that computes a
//! weight.
//!
//! A participant's next comment is drawn from candidates with a chance
//! proportional to a weight. This crate holds that draw (`stored-weights/1`,
//! today's draw over the math engine's stored `comment-priorities`;
//! `uniform/1`; the floor's draw over stored parts), the receipt every draw
//! writes, and the parameter and provenance types a receipt names, as plain
//! data with their canonical text; and the reader of a plan's stored form
//! (`stored`: the bytes a routing job stores, validated and held for the
//! draw; the writer is in `polis-routing-plan`). It evaluates no rule: the
//! functions that compute weights from frames and counts are in
//! `polis-routing-equation`,
//! which depends on this crate, never the reverse.
//!
//! Called only by polis-api's vote shadow comparison (observe mode, shadow
//! role); no live route draws with it. It is a pure library: no route, no
//! database, no clock, no logging and no randomness of its own.

#![forbid(unsafe_code)]

pub mod cache;
pub mod chain;
pub mod draw;
mod dupkeys;
pub mod floor;
pub mod params;
pub mod plan_draw;
mod receipt;
pub mod registry;
pub mod stored;
pub mod types;

pub use draw::{
    Candidates, Cdf, CorrectedProvenance, DrawFlags, DrawMode, Drawn, Lane, MIN_TOTAL,
    StoredWeight, StoredWeights, Unit, WeightProvenance, WeightsUsed, cdf, stored_weights_1,
};
pub use floor::{
    DEGENERACY_RATIO, FloorMarginals, FloorParts, FloorRule, ZERO_MASS_DONATION, floor_marginals,
    stable_cdf, uniform_1,
};
pub use params::{
    BaseCounts, ConsensusForm, CountPolicy, FloorParams, GicParams, HistoricalParams,
    HistoricalProvenance, LiftParams, MetaComments, MetaPolicy, NormalizedLiftParams,
    SymmetricGicParams, SymmetricParams, TermParams,
};
pub use plan_draw::{Column, Fallback, PairDraw, PlanDraw};
pub use registry::{ParamDoc, ParamSet, RuleDoc, RuleId, describe, lookup, params_table, resolve};
pub use stored::{
    MAX_EXCLUDE_META_COMMENTS, MAX_PAIR_BYTES, MAX_PLAN_CANDIDATES, MAX_PREFETCH_BYTES,
    MAX_READ_PEAK_BYTES, MAX_STORED_BYTES, MAX_STORED_RULE_TEXT, PAIR_FORMAT, STORED_FORMAT,
    StoredBody, StoredFloor, StoredPair, StoredPlan, StoredRefusal, StoredRule, rule_text_digest,
};
pub use types::{
    CommentId, DrawRefusal, GroupId, MAX_CANDIDATES, ParamError, Refusal, SourceId, WEIGHT_CEILING,
};
