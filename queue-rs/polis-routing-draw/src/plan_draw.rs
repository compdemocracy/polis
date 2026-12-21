//! One draw from a plan, for a request: the database's candidate ids and a
//! unit in, the comment to fetch and its receipt out, or a closed reason for
//! which the caller draws today's way instead.
//!
//! The steps are here once. The plan crate's `Plan::draw` (a plan as built)
//! and `StoredPlan::draw` (a plan read back from its stored form) both call
//! `draw_plan` with their own variant's draw, so the two are one code path.

use crate::draw::{Candidates, Cdf, Drawn, Unit};
use crate::stored::StoredPair;
use crate::types::SourceId;
use crate::types::{CommentId, DrawRefusal};

/// A draw the plan made: the comment to fetch, as the database's id, and
/// the library's receipt. Only a plan's own draw makes one; a fallback has
/// no receipt and no chance of its own here.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanDraw {
    tid: i32,
    drawn: Drawn,
}

impl PlanDraw {
    /// The comment to fetch: the receipt's comment id, never an index into
    /// the caller's list.
    pub fn tid(&self) -> i32 {
        self.tid
    }
    /// The receipt.
    pub fn drawn(&self) -> &Drawn {
        &self.drawn
    }
    pub fn into_drawn(self) -> Drawn {
        self.drawn
    }
}

/// Why the plan did not draw, so that the caller serves today's draw on the
/// same unfiltered candidates and the same unit. Closed, and no variant
/// carries a comment id. Three are invariant failures (`is_invariant`):
/// proved impossible on what the draw accepts, to be counted and looked
/// into, never treated as ordinary input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// A paired draw needs a nonnegative count of visible votes.
    MissingStage,
    /// More candidates than the plan's bound, or than the library's.
    TooManyCandidates,
    /// A candidate id that is negative.
    InvalidCandidateId,
    /// Every candidate is excluded by the plan; not the query running dry.
    AllExcluded,
    UnitOutOfRange,
    Empty,
    DuplicateCandidate,
    UnsupportedLegacyWeight,
    InvalidDrawWeight,
    TotalBelowNormal,
    ZeroMass,
    NumericDegeneracy,
    InvalidShare,
    /// A candidate the plan has no facts for (a comment newer than the read).
    NeedsBaseline,
    /// Invariant: no candidate's interval held an admitted unit.
    NoInterval,
    /// Invariant: an excluded candidate reached the draw after the filter.
    ExcludedCandidate,
    /// Invariant: the receipt's comment id does not fit the database's id.
    ReceiptIdOutOfRange,
}

impl Fallback {
    /// The reason as it is recorded.
    pub fn name(self) -> &'static str {
        match self {
            Fallback::MissingStage => "missing_stage",
            Fallback::TooManyCandidates => "too_many_candidates",
            Fallback::InvalidCandidateId => "invalid_candidate_id",
            Fallback::AllExcluded => "all_excluded",
            Fallback::UnitOutOfRange => "unit_out_of_range",
            Fallback::Empty => "empty",
            Fallback::DuplicateCandidate => "duplicate_candidate",
            Fallback::UnsupportedLegacyWeight => "unsupported_legacy_weight",
            Fallback::InvalidDrawWeight => "invalid_draw_weight",
            Fallback::TotalBelowNormal => "total_below_normal",
            Fallback::ZeroMass => "zero_mass",
            Fallback::NumericDegeneracy => "numeric_degeneracy",
            Fallback::InvalidShare => "invalid_share",
            Fallback::NeedsBaseline => "needs_baseline",
            Fallback::NoInterval => "no_interval",
            Fallback::ExcludedCandidate => "excluded_candidate",
            Fallback::ReceiptIdOutOfRange => "receipt_id_out_of_range",
        }
    }

    /// Whether this is an invariant failure rather than ordinary input.
    pub fn is_invariant(self) -> bool {
        matches!(
            self,
            Fallback::NoInterval | Fallback::ExcludedCandidate | Fallback::ReceiptIdOutOfRange
        )
    }

    /// The library's refusal as a fallback reason. A `match` with no
    /// wildcard: a refusal the library adds does not compile here until it
    /// is given its own reason.
    // Keep future library refusals a compile error, even when a wildcard
    // would currently return the same reason as the last named variant.
    #[deny(
        clippy::wildcard_enum_match_arm,
        clippy::match_wildcard_for_single_variants
    )]
    pub fn from_refusal(refusal: DrawRefusal) -> Self {
        match refusal {
            DrawRefusal::UnitOutOfRange => Fallback::UnitOutOfRange,
            DrawRefusal::Empty => Fallback::Empty,
            DrawRefusal::DuplicateCandidate(_) => Fallback::DuplicateCandidate,
            DrawRefusal::TooManyCandidates(_) => Fallback::TooManyCandidates,
            DrawRefusal::UnsupportedLegacyWeight(_) => Fallback::UnsupportedLegacyWeight,
            DrawRefusal::InvalidDrawWeight(_) => Fallback::InvalidDrawWeight,
            DrawRefusal::TotalBelowNormal => Fallback::TotalBelowNormal,
            DrawRefusal::NoInterval => Fallback::NoInterval,
            DrawRefusal::ZeroMass => Fallback::ZeroMass,
            DrawRefusal::NumericDegeneracy(_) => Fallback::NumericDegeneracy,
            DrawRefusal::InvalidShare => Fallback::InvalidShare,
            DrawRefusal::ExcludedCandidate(_) => Fallback::ExcludedCandidate,
            DrawRefusal::NeedsBaseline(_) => Fallback::NeedsBaseline,
        }
    }
}

/// Draws once, over the candidates today's query returned, in its order,
/// with the caller's unit. In order, with no retry and no second rule: the
/// bound before any copy; each id converted, checked; every id `excludes`
/// names left out, order kept; the library's `Candidates` and `Unit`; the
/// variant's own `draw`, once; the receipt's comment as the database's id.
/// The caller's slice is never indexed with the receipt's index, which
/// counts positions in the filtered list. Public only for the plan crate's
/// `Plan::draw`.
#[doc(hidden)]
pub fn draw_plan(
    sql_candidates: &[i32],
    unit: f64,
    bound: usize,
    excludes: impl Fn(CommentId) -> bool,
    draw: impl FnOnce(&Candidates, Unit) -> Result<Drawn, DrawRefusal>,
) -> Result<PlanDraw, Fallback> {
    let (candidates, unit) = plan_inputs(sql_candidates, unit, bound, excludes)?;
    let drawn = draw(&candidates, unit).map_err(Fallback::from_refusal)?;
    let tid = receipt_tid(drawn.comment())?;
    Ok(PlanDraw { tid, drawn })
}

fn receipt_tid(comment: CommentId) -> Result<i32, Fallback> {
    i32::try_from(comment.get()).map_err(|_| Fallback::ReceiptIdOutOfRange)
}

fn plan_inputs(
    sql_candidates: &[i32],
    unit: f64,
    bound: usize,
    excludes: impl Fn(CommentId) -> bool,
) -> Result<(Candidates, Unit), Fallback> {
    if sql_candidates.len() > bound {
        return Err(Fallback::TooManyCandidates);
    }
    let mut ids = Vec::with_capacity(sql_candidates.len());
    for &tid in sql_candidates {
        let id = CommentId::new(u32::try_from(tid).map_err(|_| Fallback::InvalidCandidateId)?);
        if excludes(id) {
            continue;
        }
        ids.push(id);
    }
    if ids.is_empty() && !sql_candidates.is_empty() {
        return Err(Fallback::AllExcluded);
    }
    let candidates = Candidates::new(ids).map_err(Fallback::from_refusal)?;
    let unit = Unit::new(unit).map_err(Fallback::from_refusal)?;
    Ok((candidates, unit))
}

/// The one column used throughout a paired draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Early,
    Later,
}

/// A transient receipt. Only `tid()` is needed to fetch the comment.
#[derive(Clone, Debug, PartialEq)]
pub struct PairDraw {
    tid: i32,
    column: Column,
    pick: Cdf,
    candidate_count: usize,
    candidate_order_digest: u64,
    rule_digest: [u8; 32],
    source: SourceId,
}

impl PairDraw {
    pub fn tid(&self) -> i32 {
        self.tid
    }
    pub fn column(&self) -> Column {
        self.column
    }
    pub fn probability(&self) -> f64 {
        self.pick.probability()
    }
    pub fn pick(&self) -> &Cdf {
        &self.pick
    }
    pub fn candidate_count(&self) -> usize {
        self.candidate_count
    }
    pub fn candidate_order_digest(&self) -> u64 {
        self.candidate_order_digest
    }
    pub fn rule_digest(&self) -> &[u8; 32] {
        &self.rule_digest
    }
    pub fn source(&self) -> &SourceId {
        &self.source
    }
}

impl StoredPair {
    /// Draw once in candidate order. Stage is total visible minus remaining,
    /// checked by the caller. A missing or inconsistent count refuses the draw.
    pub fn draw(
        &self,
        sql_candidates: &[i32],
        unit: f64,
        stage: Option<i64>,
    ) -> Result<PairDraw, Fallback> {
        let n = stage.filter(|&n| n >= 0).ok_or(Fallback::MissingStage)?;
        let (candidates, unit) =
            plan_inputs(sql_candidates, unit, crate::MAX_PLAN_CANDIDATES, |_| false)?;
        let column = if n < self.cutoff() {
            Column::Early
        } else {
            Column::Later
        };
        let pick = self
            .draw_column(&candidates, unit, column)
            .map_err(Fallback::from_refusal)?;
        let comment = candidates
            .ids()
            .get(pick.index())
            .ok_or(Fallback::NoInterval)?;
        Ok(PairDraw {
            tid: receipt_tid(*comment)?,
            column,
            pick,
            candidate_count: candidates.len(),
            candidate_order_digest: candidates.order_digest(),
            rule_digest: *self.rule_digest(),
            source: self.source().clone(),
        })
    }
}
