//! Comment routing's draw over given weights, and nothing that computes a
//! weight.
//!
//! This crate reads stored plans, validates their rule and source data and
//! draws once among the supplied candidates, returning a `PlanDraw`.
//!
//! The parameter registry lives here so a reader can verify the configured
//! rule without evaluating it. The equation crate computes the weights and
//! the plan crate writes them. This library has no route, database, clock,
//! logging or randomness of its own.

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
pub use plan_draw::{Fallback, PlanDraw};
pub use registry::{ParamDoc, ParamSet, RuleDoc, RuleId, describe, lookup, params_table, resolve};
pub use stored::{
    MAX_EXCLUDE_META_COMMENTS, MAX_PLAN_CANDIDATES, MAX_READ_PEAK_BYTES, MAX_STORED_BYTES,
    MAX_STORED_RULE_TEXT, STORED_FORMAT, StoredBody, StoredFloor, StoredPlan, StoredRefusal,
    StoredRule, rule_text_digest,
};
pub use types::{
    CommentId, DrawRefusal, GroupId, MAX_CANDIDATES, ParamError, Refusal, SourceId, WEIGHT_CEILING,
};
