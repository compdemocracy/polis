//! The plan's stored form, read: the reader that validates the canonical
//! bytes a routing job stored and holds what the draw reads.
//!
//! The writer is in `polis-routing-plan` (`Plan::to_stored`), beside the
//! build it writes from; this crate holds only the reader, so a program that
//! only loads and draws stored weights (the web side) reads them without a
//! dependency that can compute a weight. The layout is the one the plan
//! crate's README gives field by field under "The stored form".
//!
//! The reader evaluates no rule: it checks the bytes, the rule's spelling and
//! digest, and holds the parts through the same constructors a build uses
//! (`StoredWeights::new`, the registry's `ParamSet::from_plain`). Nothing
//! here reads a clock, a file, the network or the environment, and no
//! participant id is read: a plan holds comment ids and source ids only.

use crate::draw::{CorrectedProvenance, StoredWeight, StoredWeights, stored_weights_1};
use crate::floor::{draw_stored_floor, uniform_1};
use crate::params::{BaseCounts, FloorParams, MetaPolicy};
use crate::plan_draw::{Fallback, PlanDraw, draw_plan};
use crate::registry::{ParamSet, resolve};
use crate::types::{CommentId, SourceId, WEIGHT_CEILING};
use core::cmp::Ordering;
use core::mem::size_of;
use sha2::{Digest as _, Sha256};

/// The original format name. Its reader refuses every other name.
pub const STORED_FORMAT: &str = "routing-plan-stored/1";

/// Paired tickets have a separate reader and byte limit.
pub const PAIR_FORMAT: &str = "routing-plan-stored/2";

/// The most candidates any plan draws over: the default comment limit of a
/// projection. A longer list is today's draw, refused before any copy.
pub const MAX_PLAN_CANDIDATES: usize = 40_000;

/// The most comments, and the most candidates, a floor plan with
/// `meta_policy = exclude` is built for or draws over. An upper refusal
/// bound while the exclude-meta cost is open, not a measured serving
/// envelope: a conversation over it keeps today's draw.
pub const MAX_EXCLUDE_META_COMMENTS: usize = 10_000;

/// The byte values of the layout, shared by the reader here and the writer
/// in the plan crate so that both name each value once.
#[doc(hidden)]
pub mod layout {
    pub const KIND_STORED_WEIGHTS: u8 = 0;
    pub const KIND_UNIFORM: u8 = 1;
    pub const KIND_FLOOR: u8 = 2;
    pub const KIND_PAIR: u8 = 3;
    pub const PAIR_ENTRY_BYTES: usize = super::ID_BYTES + 2 * 8;

    pub const ABSENT: u8 = 0;
    pub const PRESENT: u8 = 1;

    /// The stored map's provenance: the math engine's stored
    /// `comment-priorities`, the only one a plan's map has (a build reads
    /// the map from the math result).
    pub const PROVENANCE_MATH_ENGINE_STORED: u8 = 0;
    /// Written for any other provenance, which no plan the plan crate
    /// builds holds; the reader refuses it, so it can never be read back as
    /// the first.
    pub const PROVENANCE_OTHER: u8 = 0xff;

    pub const WEIGHT_NUMBER: u8 = 0;
    pub const WEIGHT_NULL: u8 = 1;
    pub const WEIGHT_FALSE: u8 = 2;

    pub const COUNTS_PREVIOUS: u8 = 0;
    pub const COUNTS_LATEST: u8 = 1;
}
use layout::*;

/// The fewest bytes one entry of each list takes, so that a count is checked
/// against what is left before anything is allocated for it.
const ID_BYTES: usize = 4;
const STORED_ENTRY_MIN: usize = ID_BYTES + 1;
const SCORED_ENTRY: usize = ID_BYTES + 8;
const TEXT_MIN: usize = 4;

/// The longest rule text the reader accepts. Every rule the plan crate
/// builds spells itself in far fewer bytes (a test there holds that); the
/// reader refuses a longer one as `TooLarge` before hashing it.
pub const MAX_STORED_RULE_TEXT: usize = 4096;

/// The longest source id the library admits (`SourceId::new`).
const MAX_SOURCE_TEXT: usize = 128;
const SOURCE_FIELD_MAX: usize = TEXT_MIN + MAX_SOURCE_TEXT;
const OPTIONAL_SOURCE_MAX: usize = 1 + SOURCE_FIELD_MAX;
const COUNT_BYTES: usize = 4;

/// The header at its longest: format name, rule text, digest, variant,
/// source id.
const HEADER_MAX: usize =
    1 + STORED_FORMAT.len() + TEXT_MIN + MAX_STORED_RULE_TEXT + 32 + 1 + SOURCE_FIELD_MAX;

const PAIR_HEADER_MAX: usize =
    1 + PAIR_FORMAT.len() + TEXT_MIN + MAX_STORED_RULE_TEXT + 32 + 1 + SOURCE_FIELD_MAX;
/// Maximum length for a paired row, checked before parsing its header.
pub const MAX_PAIR_BYTES: usize =
    PAIR_HEADER_MAX + COUNT_BYTES + MAX_PLAN_CANDIDATES * PAIR_ENTRY_BYTES;

/// Bytes to allow per row before fetching a batch that may contain either format.
pub const MAX_PREFETCH_BYTES: usize = if MAX_PAIR_BYTES > MAX_STORED_BYTES {
    MAX_PAIR_BYTES
} else {
    MAX_STORED_BYTES
};

/// Stored weights at their longest: a map of `MAX_PLAN_CANDIDATES` numbers.
const STORED_WEIGHTS_BODY_MAX: usize =
    1 + SOURCE_FIELD_MAX + 1 + COUNT_BYTES + MAX_PLAN_CANDIDATES * (STORED_ENTRY_MIN + 8);

/// The floor at its longest: `MAX_PLAN_CANDIDATES` comments, all scored
/// (the costliest entry), and `MAX_PLAN_CANDIDATES` meta ids.
const FLOOR_BODY_MAX: usize = 8
    + 1
    + SOURCE_FIELD_MAX
    + SOURCE_FIELD_MAX
    + 2 * OPTIONAL_SOURCE_MAX
    + COUNT_BYTES
    + COUNT_BYTES
    + MAX_PLAN_CANDIDATES * SCORED_ENTRY
    + COUNT_BYTES
    + COUNT_BYTES
    + COUNT_BYTES
    + MAX_PLAN_CANDIDATES * ID_BYTES;

/// The largest original stored form, in bytes: the longest header
/// and the longest body of any variant at the largest plan a build makes
/// (`MAX_PLAN_CANDIDATES` comments). Longer bytes are refused as
/// `TooLarge` before anything is read, so a loader can check a row's
/// length against this before it fetches the row.
pub const MAX_STORED_BYTES: usize = HEADER_MAX
    + if FLOOR_BODY_MAX > STORED_WEIGHTS_BODY_MAX {
        FLOOR_BODY_MAX
    } else {
        STORED_WEIGHTS_BODY_MAX
    };

/// A rule's identity: the SHA-256 of its canonical plain text alone. The
/// plan crate's `RuleConfig::digest` is this function of `to_plain`.
pub fn rule_text_digest(plain: &str) -> [u8; 32] {
    Sha256::digest(plain.as_bytes()).into()
}

/// Why bytes are not a stored plan. Closed, and no variant carries a comment
/// id or any of the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoredRefusal {
    /// The bytes do not begin with the expected format name.
    UnknownFormat,
    /// The bytes end before a field they declare.
    Truncated,
    /// Bytes remain after the last field.
    TrailingBytes,
    /// A text field that is not UTF-8.
    NotUtf8,
    /// The digest is not the SHA-256 of the rule text stored with it.
    RuleDigestMismatch,
    /// The rule text is not a rule a plan is built for, in its one spelling.
    InvalidRule,
    /// A variant byte this format does not name.
    UnknownKind,
    /// The variant is not the one the rule draws with.
    KindNotRule,
    /// An invalid source id or a different capture than the one expected.
    InvalidSource,
    /// A presence, weight or count-policy byte this format does not name.
    UnknownTag,
    /// A stored map whose provenance is not the math engine's stored map.
    UnsupportedProvenance,
    /// Comment ids not in ascending order.
    OutOfOrder,
    /// A comment id given twice in one list.
    DuplicateId,
    /// A non-finite weight or a floor or paired weight outside its range.
    InvalidWeight,
    /// The floor share stored is not the rule's, bit for bit.
    FloorShareMismatch,
    /// Base counts under a policy the rule does not read.
    BaseCountsMismatch,
    /// Terms composed with the weights: no rule a plan is built for has any.
    Terms,
    /// A comment both scored and unscored, or scored or unscored and also
    /// excluded.
    OverlappingSets,
    /// More than a build makes: bytes beyond the version's bound, a rule
    /// text longer than `MAX_STORED_RULE_TEXT`, a map or pair list of more than
    /// `MAX_PLAN_CANDIDATES` entries, a floor whose scored, unscored and
    /// excluded comments together number more than `MAX_PLAN_CANDIDATES`
    /// (`MAX_EXCLUDE_META_COMMENTS` under `meta_policy = exclude`), or more
    /// than `MAX_PLAN_CANDIDATES` meta ids. Checked before anything is
    /// allocated for the list.
    TooLarge,
}

impl StoredRefusal {
    /// The reason as it is recorded.
    pub fn name(self) -> &'static str {
        match self {
            StoredRefusal::UnknownFormat => "unknown_format",
            StoredRefusal::Truncated => "truncated",
            StoredRefusal::TrailingBytes => "trailing_bytes",
            StoredRefusal::NotUtf8 => "not_utf8",
            StoredRefusal::RuleDigestMismatch => "rule_digest_mismatch",
            StoredRefusal::InvalidRule => "invalid_rule",
            StoredRefusal::UnknownKind => "unknown_kind",
            StoredRefusal::KindNotRule => "kind_not_rule",
            StoredRefusal::InvalidSource => "invalid_source",
            StoredRefusal::UnknownTag => "unknown_tag",
            StoredRefusal::UnsupportedProvenance => "unsupported_provenance",
            StoredRefusal::OutOfOrder => "out_of_order",
            StoredRefusal::DuplicateId => "duplicate_id",
            StoredRefusal::InvalidWeight => "invalid_weight",
            StoredRefusal::FloorShareMismatch => "floor_share_mismatch",
            StoredRefusal::BaseCountsMismatch => "base_counts_mismatch",
            StoredRefusal::Terms => "terms",
            StoredRefusal::OverlappingSets => "overlapping_sets",
            StoredRefusal::TooLarge => "too_large",
        }
    }
}

/// The rule a stored plan was built for: the three a plan is built for
/// (the plan crate's `RuleConfig`, which converts from this one variant for
/// variant).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StoredRule {
    /// `stored-weights/1`: today's draw over the stored map.
    StoredWeights1,
    /// `uniform/1`: every candidate alike.
    Uniform1,
    /// `symmetric-gic-floor/2` over `symmetric-gic/2` weights.
    SymmetricGicFloor2(FloorParams),
}

impl StoredRule {
    /// Reads the rule from its stored text: the library's canonical plain
    /// form, in its one spelling, of one of the three rules, with the count
    /// policy its version fixes. Exactly what the plan crate's
    /// `RuleConfig::parse` accepts with the rule's own count policy.
    fn from_stored_text(plain: &str) -> Result<Self, StoredRefusal> {
        let set = ParamSet::from_plain(plain).map_err(|_| StoredRefusal::InvalidRule)?;
        let rule = match set {
            ParamSet::StoredWeights1 => StoredRule::StoredWeights1,
            ParamSet::Uniform1 => StoredRule::Uniform1,
            ParamSet::SymmetricGicFloor2(p) => StoredRule::SymmetricGicFloor2(p),
            // The original format admits only these three, even as the
            // registry gains rules that require a different stored form.
            _ => return Err(StoredRefusal::InvalidRule),
        };
        // One spelling per configuration, so its identity is its text.
        if set.to_plain() != plain {
            return Err(StoredRefusal::InvalidRule);
        }
        let id = set.rule();
        if let Some(policy) = id.count_policy()
            && resolve(id.name(), policy.name()).map_err(|_| StoredRefusal::InvalidRule)? != id
        {
            return Err(StoredRefusal::InvalidRule);
        }
        Ok(rule)
    }

    /// The rule with its complete parameters.
    pub fn param_set(&self) -> ParamSet {
        match self {
            StoredRule::StoredWeights1 => ParamSet::StoredWeights1,
            StoredRule::Uniform1 => ParamSet::Uniform1,
            StoredRule::SymmetricGicFloor2(p) => ParamSet::SymmetricGicFloor2(*p),
        }
    }

    /// The canonical plain form.
    pub fn to_plain(&self) -> String {
        self.param_set().to_plain()
    }

    /// The rule's identity: `rule_text_digest` of `to_plain`.
    pub fn digest(&self) -> [u8; 32] {
        rule_text_digest(&self.to_plain())
    }
}

/// The parts of a `symmetric-gic-floor/2` plan that its draw and its receipt
/// read: the floor's parameters (from the rule), the weights' provenance (the
/// base counts with their policy, the extremity, groups and term sources, the
/// terms), each scored comment's weight, the unscored and excluded comments,
/// and the meta comments the plan was built with. Every list is in ascending
/// comment id. A scored comment's explanation is not kept: neither the draw
/// nor its receipt reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredFloor {
    params: FloorParams,
    base_counts: BaseCounts,
    current_extremity: SourceId,
    current_groups: Option<SourceId>,
    term_source: Option<SourceId>,
    terms: Vec<String>,
    scored: Vec<(CommentId, f64)>,
    unscored: Vec<CommentId>,
    excluded: Vec<CommentId>,
    meta: Vec<CommentId>,
}

impl StoredFloor {
    /// The parts, as the plan crate's writer takes them from a built floor
    /// plan. Unchecked: the writer's input is a built plan, whose lists are
    /// already ascending and disjoint; the reader checks what it reads.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn from_built_parts(
        params: FloorParams,
        base_counts: BaseCounts,
        current_extremity: SourceId,
        current_groups: Option<SourceId>,
        term_source: Option<SourceId>,
        terms: Vec<String>,
        scored: Vec<(CommentId, f64)>,
        unscored: Vec<CommentId>,
        excluded: Vec<CommentId>,
        meta: Vec<CommentId>,
    ) -> Self {
        Self {
            params,
            base_counts,
            current_extremity,
            current_groups,
            term_source,
            terms,
            scored,
            unscored,
            excluded,
            meta,
        }
    }

    pub fn params(&self) -> &FloorParams {
        &self.params
    }
    pub fn floor_share(&self) -> f64 {
        self.params.floor_share()
    }
    pub fn base_counts(&self) -> &BaseCounts {
        &self.base_counts
    }
    pub fn current_extremity(&self) -> &SourceId {
        &self.current_extremity
    }
    pub fn current_groups(&self) -> Option<&SourceId> {
        self.current_groups.as_ref()
    }
    pub fn term_source(&self) -> Option<&SourceId> {
        self.term_source.as_ref()
    }
    /// The terms' canonical text, as stored: always empty in what the
    /// reader accepts.
    pub fn terms(&self) -> &[String] {
        &self.terms
    }
    /// Each scored comment and its weight, in ascending id.
    pub fn scored(&self) -> &[(CommentId, f64)] {
        &self.scored
    }
    pub fn unscored(&self) -> &[CommentId] {
        &self.unscored
    }
    pub fn excluded(&self) -> &[CommentId] {
        &self.excluded
    }
    pub fn meta(&self) -> &[CommentId] {
        &self.meta
    }
    /// A scored comment's weight.
    pub fn weight(&self, id: CommentId) -> Option<f64> {
        let at = self.scored.binary_search_by_key(&id, |(i, _)| *i).ok()?;
        self.scored.get(at).map(|(_, w)| *w)
    }
    /// Whether the plan excludes `id`, as the built plan's `excludes` does:
    /// under `meta_policy = exclude` a meta comment of the plan, under any
    /// policy a comment its weights list as excluded.
    pub fn excludes(&self, id: CommentId) -> bool {
        (self.excludes_meta() && self.meta.binary_search(&id).is_ok())
            || self.excluded.binary_search(&id).is_ok()
    }
    fn excludes_meta(&self) -> bool {
        self.params.base().base().meta_policy() == MetaPolicy::Exclude
    }
    /// What computed the weights, as the built plan's receipt names it. The
    /// terms are none: the reader refuses a floor with any.
    pub(crate) fn provenance(&self) -> CorrectedProvenance {
        CorrectedProvenance {
            params: ParamSet::SymmetricGic2(*self.params.base()),
            base_counts: self.base_counts.clone(),
            current_extremity: self.current_extremity.clone(),
            current_groups: self.current_groups.clone(),
            terms: Vec::new(),
            term_source: self.term_source.clone(),
        }
    }

    fn read(r: &mut Reader<'_>, params: FloorParams) -> Result<Self, StoredRefusal> {
        let share = r.f64()?;
        if share.to_bits() != params.floor_share().to_bits() {
            return Err(StoredRefusal::FloorShareMismatch);
        }
        let base_counts = match r.byte()? {
            COUNTS_PREVIOUS => BaseCounts::Previous(r.source()?),
            COUNTS_LATEST => BaseCounts::Latest(r.source()?),
            _ => return Err(StoredRefusal::UnknownTag),
        };
        // `symmetric-gic-floor/2` reads the counts of the update it was
        // built from (`base-counts:lag-0`).
        if !matches!(base_counts, BaseCounts::Latest(_)) {
            return Err(StoredRefusal::BaseCountsMismatch);
        }
        let current_extremity = r.source()?;
        let current_groups = r.optional()?;
        let term_source = r.optional()?;
        if r.count(TEXT_MIN)? != 0 {
            return Err(StoredRefusal::Terms);
        }
        // The most comments a build makes the plan know: the build refuses
        // an exclude floor over `MAX_EXCLUDE_META_COMMENTS`, and no source it
        // admits has more than `MAX_PLAN_CANDIDATES` comments. The meta ids
        // are bounded by the source alone, under either policy.
        let bound = if params.base().base().meta_policy() == MetaPolicy::Exclude {
            MAX_EXCLUDE_META_COMMENTS
        } else {
            MAX_PLAN_CANDIDATES
        };
        let n = r.bounded(SCORED_ENTRY, bound)?;
        let mut scored = Vec::with_capacity(n);
        let mut last = None;
        for _ in 0..n {
            let id = r.next_id(&mut last)?;
            let weight = r.f64()?;
            if !(weight.is_finite() && (0.0..=WEIGHT_CEILING).contains(&weight)) {
                return Err(StoredRefusal::InvalidWeight);
            }
            scored.push((id, weight));
        }
        let unscored = r.ids(bound.saturating_sub(scored.len()))?;
        let excluded = r.ids(
            bound
                .saturating_sub(scored.len())
                .saturating_sub(unscored.len()),
        )?;
        let meta = r.ids(MAX_PLAN_CANDIDATES)?;
        let scored_ids: Vec<CommentId> = scored.iter().map(|(id, _)| *id).collect();
        if !disjoint(&scored_ids, &unscored)
            || !disjoint(&scored_ids, &excluded)
            || !disjoint(&unscored, &excluded)
        {
            return Err(StoredRefusal::OverlappingSets);
        }
        Ok(Self {
            params,
            base_counts,
            current_extremity,
            current_groups,
            term_source,
            terms: Vec::new(),
            scored,
            unscored,
            excluded,
            meta,
        })
    }
}

/// Whether two ascending lists share no id.
fn disjoint(a: &[CommentId], b: &[CommentId]) -> bool {
    let (mut i, mut j) = (a.iter().peekable(), b.iter().peekable());
    while let (Some(x), Some(y)) = (i.peek(), j.peek()) {
        match x.cmp(y) {
            Ordering::Less => {
                i.next();
            }
            Ordering::Greater => {
                j.next();
            }
            Ordering::Equal => return false,
        }
    }
    true
}

/// What a stored plan draws over, by variant.
#[derive(Clone, Debug, PartialEq)]
pub enum StoredBody {
    /// `stored-weights/1`: the stored map, or none, and its length.
    StoredWeights {
        map: Option<StoredWeights>,
        entries: usize,
    },
    /// `uniform/1`: nothing more.
    Uniform,
    /// `symmetric-gic-floor/2`: the floor's parts.
    Floor(StoredFloor),
}

/// A plan read back from its stored form: its rule, the rule's digest as
/// stored, the source id every receipt names, and what its draw reads.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredPlan {
    rule: StoredRule,
    digest: [u8; 32],
    source: SourceId,
    body: StoredBody,
}

/// The fixed allowance `StoredPlan::charged_bytes` adds for what it does not
/// list by name (the allocator's rounding, a few small allocations).
const CHARGE_FIXED: u64 = 1024;
/// A source id's text at its longest.
const SOURCE_ID_BYTES: u64 = MAX_SOURCE_TEXT as u64;

/// What any plan is charged before its body: as `StoredPlan::charged_bytes`.
const PLAN_BASE_CHARGE: u64 =
    2 * size_of::<usize>() as u64 + size_of::<StoredPlan>() as u64 + SOURCE_ID_BYTES + CHARGE_FIXED;
/// One stored map entry's charge, as `StoredPlan::charged_bytes`.
const MAP_ENTRY_CHARGE: u64 =
    3 * (size_of::<CommentId>() + size_of::<StoredWeight>()) as u64 + 2 * size_of::<usize>() as u64;
const MAX_CANDIDATES: u64 = MAX_PLAN_CANDIDATES as u64;
/// A stored map at its largest: the plan as charged, and the entries the
/// read collects before they become the map.
const MAP_READ_PEAK: u64 = PLAN_BASE_CHARGE
    + SOURCE_ID_BYTES
    + MAP_ENTRY_CHARGE * (12 + MAX_CANDIDATES)
    + MAX_CANDIDATES * size_of::<(CommentId, StoredWeight)>() as u64;
/// A floor at its largest: the plan as charged (scored comments, the
/// unscored and excluded together, the meta ids), and the scored ids the
/// read lists while it checks the sets are disjoint.
const FLOOR_READ_PEAK: u64 = PLAN_BASE_CHARGE
    + 4 * SOURCE_ID_BYTES
    + MAX_CANDIDATES * size_of::<(CommentId, f64)>() as u64
    + 3 * MAX_CANDIDATES * size_of::<CommentId>() as u64;

/// An upper bound, in bytes, on the heap a read of either format takes at
/// its peak. Count the largest body and any temporary allocations,
/// twice over for the allocator's rounding and the rule text's parse. A
/// loader reserves it before it reads a row, so the plan being read is
/// charged before it is held; a test measures the peak against it.
pub const MAX_READ_PEAK_BYTES: u64 = 2 * {
    let single = if MAP_READ_PEAK > FLOOR_READ_PEAK {
        MAP_READ_PEAK
    } else {
        FLOOR_READ_PEAK
    };
    if PAIR_READ_PEAK > single {
        PAIR_READ_PEAK
    } else {
        single
    }
};

/// A pair as built or read back. The rule text comes from the registry.
/// Scores stay in ascending id order, including when ids are sparse.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredPair {
    plain: Box<str>,
    digest: [u8; 32],
    source: SourceId,
    cutoff: i64,
    entry: f64,
    scores: Box<[(CommentId, f64, f64)]>,
}

const PAIR_BASE: u64 =
    2 * size_of::<usize>() as u64 + size_of::<StoredPair>() as u64 + SOURCE_ID_BYTES + CHARGE_FIXED;
const PAIR_ROW: u64 = size_of::<(CommentId, f64, f64)>() as u64;
const PAIR_READ_PEAK: u64 = PAIR_BASE + MAX_STORED_RULE_TEXT as u64 + MAX_CANDIDATES * PAIR_ROW;

fn check_tickets(early: f64, later: f64) -> Result<(), StoredRefusal> {
    if [early, later]
        .into_iter()
        .all(|w| w > 0.0 && w <= WEIGHT_CEILING)
    {
        Ok(())
    } else {
        Err(StoredRefusal::InvalidWeight)
    }
}

impl StoredPair {
    // The registry supplies both values from the same validated rule.
    // Never infer either one from scores or accept a different family.
    fn empty(
        plain: &str,
        source: &SourceId,
        digest: [u8; 32],
        resolve_rule: impl FnOnce(&str) -> Option<(u32, f64)>,
    ) -> Result<Self, StoredRefusal> {
        if !plain.starts_with(r#"{"rule":"divisive-gic/1","params":{"#) {
            return Err(StoredRefusal::InvalidRule);
        }
        let (cutoff, entry) = resolve_rule(plain).ok_or(StoredRefusal::InvalidRule)?;
        if cutoff == 0 || !(entry > 0.0 && entry <= WEIGHT_CEILING) {
            return Err(StoredRefusal::InvalidRule);
        }
        Ok(Self {
            plain: plain.into(),
            digest,
            source: source.clone(),
            cutoff: i64::from(cutoff),
            entry,
            scores: Box::default(),
        })
    }

    /// Accept the job's ordered scores. The resolver must return (h, w)
    /// only for the configured rule's exact canonical text under lag 0.
    #[doc(hidden)]
    pub fn from_scores(
        plain: &str,
        source: &SourceId,
        scores: &[(CommentId, f64, f64)],
        resolve_rule: impl FnOnce(&str) -> Option<(u32, f64)>,
    ) -> Result<Self, StoredRefusal> {
        if scores.len() > MAX_PLAN_CANDIDATES || plain.len() > MAX_STORED_RULE_TEXT {
            return Err(StoredRefusal::TooLarge);
        }
        let mut plan = Self::empty(plain, source, rule_text_digest(plain), resolve_rule)?;
        let mut last = None;
        for &(id, early, later) in scores {
            check_order(id, &mut last)?;
            check_tickets(early, later)?;
        }
        plan.scores = scores.into();
        Ok(plan)
    }

    /// Read a paired result for the expected capture. The resolver must
    /// return (h, w) only for the configured registry rule's exact canonical
    /// text under lag 0. The caller verifies the whole output digest.
    pub fn read(
        bytes: &[u8],
        expected_source: &SourceId,
        resolve_rule: impl FnOnce(&str) -> Option<(u32, f64)>,
    ) -> Result<Self, StoredRefusal> {
        if bytes.len() > MAX_PAIR_BYTES {
            return Err(StoredRefusal::TooLarge);
        }
        let mut r = Reader { rest: bytes };
        let (plain, digest) = r.header(PAIR_FORMAT)?;
        match r.byte()? {
            KIND_PAIR => {}
            KIND_STORED_WEIGHTS | KIND_UNIFORM | KIND_FLOOR => {
                return Err(StoredRefusal::KindNotRule);
            }
            _ => return Err(StoredRefusal::UnknownKind),
        }
        if r.text()? != expected_source.as_str() {
            return Err(StoredRefusal::InvalidSource);
        }
        let n = r.bounded(PAIR_ENTRY_BYTES, MAX_PLAN_CANDIDATES)?;
        if r.rest.len() != n * PAIR_ENTRY_BYTES {
            return Err(StoredRefusal::TrailingBytes);
        }
        let mut plan = Self::empty(plain, expected_source, digest, resolve_rule)?;
        let mut scores = Vec::new();
        scores
            .try_reserve_exact(n)
            .map_err(|_| StoredRefusal::TooLarge)?;
        let mut last = None;
        for _ in 0..n {
            let id = r.next_id(&mut last)?;
            let (early, later) = (r.f64()?, r.f64()?);
            check_tickets(early, later)?;
            scores.push((id, early, later));
        }
        plan.scores = scores.into_boxed_slice();
        Ok(plan)
    }

    pub fn plain(&self) -> &str {
        &self.plain
    }
    pub fn rule_digest(&self) -> &[u8; 32] {
        &self.digest
    }
    pub fn source(&self) -> &SourceId {
        &self.source
    }
    pub fn cutoff(&self) -> i64 {
        self.cutoff
    }
    pub fn entry(&self) -> f64 {
        self.entry
    }
    pub fn scores(&self) -> &[(CommentId, f64, f64)] {
        &self.scores
    }
    pub fn tickets(&self, id: CommentId) -> Option<(f64, f64)> {
        let i = self.scores.binary_search_by_key(&id, |row| row.0).ok()?;
        self.scores.get(i).map(|&(_, early, later)| (early, later))
    }
    /// Retained charge for an exact slice, including its in-memory padding.
    pub fn charged_bytes(&self) -> u64 {
        PAIR_BASE
            .saturating_add(self.plain.len() as u64)
            .saturating_add((self.scores.len() as u64).saturating_mul(PAIR_ROW))
    }
}

impl StoredPlan {
    /// Validates the bytes and holds the plan. Refused, never repaired:
    /// any format name but `STORED_FORMAT`, a rule text that is not one of
    /// the three rules in its one spelling, a digest that is not that
    /// text's, a variant that is not the rule's, any unknown byte, ids out of
    /// order or given twice, a field cut short, and anything after the last
    /// field; and anything larger than a build makes (`TooLarge`). Every
    /// count is checked against its bound and the bytes left before anything
    /// is allocated for it.
    pub fn read(bytes: &[u8]) -> Result<StoredPlan, StoredRefusal> {
        if bytes.len() > MAX_STORED_BYTES {
            return Err(StoredRefusal::TooLarge);
        }
        let mut r = Reader { rest: bytes };
        let (plain, digest) = r.header(STORED_FORMAT)?;
        let rule = StoredRule::from_stored_text(plain)?;
        let kind = r.byte()?;
        let expected = match rule {
            StoredRule::StoredWeights1 => KIND_STORED_WEIGHTS,
            StoredRule::Uniform1 => KIND_UNIFORM,
            StoredRule::SymmetricGicFloor2(_) => KIND_FLOOR,
        };
        if kind > KIND_FLOOR {
            return Err(StoredRefusal::UnknownKind);
        }
        if kind != expected {
            return Err(StoredRefusal::KindNotRule);
        }
        let source = r.source()?;
        let body = match rule {
            StoredRule::Uniform1 => StoredBody::Uniform,
            StoredRule::StoredWeights1 => match r.byte()? {
                ABSENT => StoredBody::StoredWeights {
                    map: None,
                    entries: 0,
                },
                PRESENT => {
                    let (map, entries) = read_map(&mut r)?;
                    StoredBody::StoredWeights {
                        map: Some(map),
                        entries,
                    }
                }
                _ => return Err(StoredRefusal::UnknownTag),
            },
            StoredRule::SymmetricGicFloor2(params) => {
                StoredBody::Floor(StoredFloor::read(&mut r, params)?)
            }
        };
        if !r.rest.is_empty() {
            return Err(StoredRefusal::TrailingBytes);
        }
        Ok(StoredPlan {
            rule,
            digest,
            source,
            body,
        })
    }

    pub fn rule(&self) -> &StoredRule {
        &self.rule
    }
    /// The rule's digest as stored: `StoredRule::digest` of `rule()`.
    pub fn rule_digest(&self) -> &[u8; 32] {
        &self.digest
    }
    /// The source id every receipt of this plan names.
    pub fn source(&self) -> &SourceId {
        &self.source
    }
    pub fn body(&self) -> &StoredBody {
        &self.body
    }
    /// The stored map of a stored-weights plan (`None` for no map and for
    /// the other variants).
    pub fn stored_weights(&self) -> Option<&StoredWeights> {
        match &self.body {
            StoredBody::StoredWeights { map, .. } => map.as_ref(),
            StoredBody::Uniform | StoredBody::Floor(_) => None,
        }
    }
    /// The floor's parts; `None` for the other variants.
    pub fn floor(&self) -> Option<&StoredFloor> {
        match &self.body {
            StoredBody::Floor(floor) => Some(floor),
            StoredBody::StoredWeights { .. } | StoredBody::Uniform => None,
        }
    }

    /// The most candidates this plan draws over: `MAX_EXCLUDE_META_COMMENTS`
    /// for a floor with `meta_policy = exclude`, else `MAX_PLAN_CANDIDATES`.
    pub fn candidate_bound(&self) -> usize {
        match &self.body {
            StoredBody::Floor(f) if f.excludes_meta() => MAX_EXCLUDE_META_COMMENTS,
            StoredBody::Floor(_) | StoredBody::StoredWeights { .. } | StoredBody::Uniform => {
                MAX_PLAN_CANDIDATES
            }
        }
    }

    /// Draws once, as the plan this one was stored from draws: the same
    /// steps (`plan_draw::draw_plan`) and the same library draw, with the
    /// same receipt. A pure function of the plan, the candidates and the
    /// unit; every refusal is a reason to draw today's way.
    ///
    /// A candidate the plan holds no score for is the rule's to decide, not
    /// this function's: `stored-weights/1` counts it as 1
    /// (`stored_weights_1`, as today's draw does), `uniform/1` reads no
    /// score, and the floor counts it as 1 only when the plan lists it as
    /// unscored, and refuses the draw (`NeedsBaseline`) for a comment the
    /// plan does not know.
    pub fn draw(&self, sql_candidates: &[i32], unit: f64) -> Result<PlanDraw, Fallback> {
        // A floor under `meta_policy = exclude` drops what it excludes.
        let excludes = |id: CommentId| match &self.body {
            StoredBody::Floor(f) => f.excludes_meta() && f.excludes(id),
            StoredBody::StoredWeights { .. } | StoredBody::Uniform => false,
        };
        draw_plan(
            sql_candidates,
            unit,
            self.candidate_bound(),
            excludes,
            |candidates, unit| match &self.body {
                StoredBody::StoredWeights { map, .. } => {
                    stored_weights_1(map.as_ref(), candidates, unit, &self.source)
                }
                StoredBody::Uniform => uniform_1(candidates, unit, &self.source),
                StoredBody::Floor(f) => draw_stored_floor(f, candidates, unit, &self.source),
            },
        )
    }

    /// An upper bound, in bytes, on what this plan holds for as long as it
    /// lives, with one shared pointer around it: the plan itself, its source
    /// ids at their longest, every map entry at three times its key and value
    /// plus two pointers (an ordered map's nodes hold at most eleven entries
    /// and twelve edges, and are never less than half full but at the root),
    /// every list at its length, and a fixed allowance. Charged by the
    /// stored parts' own sizes; a floor read back is not charged as the built
    /// floor plan is (the built plan also holds explanations the stored form
    /// leaves out). Checked arithmetic; an overflow charges `u64::MAX`.
    pub fn charged_bytes(&self) -> u64 {
        self.charge().unwrap_or(u64::MAX)
    }

    fn charge(&self) -> Option<u64> {
        let sz = |n: usize| n as u64;
        // The shared pointer's two counters and the plan, inline.
        let mut total = sz(size_of::<usize>())
            .checked_mul(2)?
            .checked_add(sz(size_of::<StoredPlan>()))?;
        total = total.checked_add(SOURCE_ID_BYTES)?;
        total = total.checked_add(CHARGE_FIXED)?;
        let entry = sz(size_of::<CommentId>())
            .checked_add(sz(size_of::<StoredWeight>()))?
            .checked_mul(3)?
            .checked_add(sz(size_of::<usize>()).checked_mul(2)?)?;
        let id = sz(size_of::<CommentId>());
        match &self.body {
            StoredBody::Uniform => {}
            StoredBody::StoredWeights { map, entries } => {
                if map.is_some() {
                    total = total.checked_add(SOURCE_ID_BYTES)?;
                    // A node at the least, then each entry.
                    total = total.checked_add(entry.checked_mul(12)?)?;
                    total = total.checked_add(sz(*entries).checked_mul(entry)?)?;
                }
            }
            StoredBody::Floor(f) => {
                // Base counts, extremity, groups and term source ids.
                total = total.checked_add(SOURCE_ID_BYTES.checked_mul(4)?)?;
                let scored = sz(size_of::<(CommentId, f64)>());
                total = total.checked_add(sz(f.scored.capacity()).checked_mul(scored)?)?;
                for list in [&f.unscored, &f.excluded, &f.meta] {
                    total = total.checked_add(sz(list.capacity()).checked_mul(id)?)?;
                }
                for t in &f.terms {
                    total = total.checked_add(sz(size_of::<String>()))?;
                    total = total.checked_add(sz(t.capacity()))?;
                }
            }
        }
        Some(total)
    }
}

fn read_map(r: &mut Reader<'_>) -> Result<(StoredWeights, usize), StoredRefusal> {
    let source = r.source()?;
    if r.byte()? != PROVENANCE_MATH_ENGINE_STORED {
        return Err(StoredRefusal::UnsupportedProvenance);
    }
    let n = r.bounded(STORED_ENTRY_MIN, MAX_PLAN_CANDIDATES)?;
    let mut entries = Vec::with_capacity(n);
    let mut last = None;
    for _ in 0..n {
        let id = r.next_id(&mut last)?;
        let weight = match r.byte()? {
            WEIGHT_NUMBER => {
                let x = r.f64()?;
                if !x.is_finite() {
                    return Err(StoredRefusal::InvalidWeight);
                }
                StoredWeight::Number(x)
            }
            WEIGHT_NULL => StoredWeight::Null,
            WEIGHT_FALSE => StoredWeight::False,
            _ => return Err(StoredRefusal::UnknownTag),
        };
        entries.push((id, weight));
    }
    let map = StoredWeights::new(source, entries).map_err(|_| StoredRefusal::DuplicateId)?;
    Ok((map, n))
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn header(&mut self, format: &str) -> Result<(&'a str, [u8; 32]), StoredRefusal> {
        let name_len = usize::from(self.byte().map_err(|_| StoredRefusal::UnknownFormat)?);
        let name = self
            .take(name_len)
            .map_err(|_| StoredRefusal::UnknownFormat)?;
        if name != format.as_bytes() {
            return Err(StoredRefusal::UnknownFormat);
        }
        let plain = self.text()?;
        if plain.len() > MAX_STORED_RULE_TEXT {
            return Err(StoredRefusal::TooLarge);
        }
        let digest = self.array::<32>()?;
        if digest != rule_text_digest(plain) {
            return Err(StoredRefusal::RuleDigestMismatch);
        }
        Ok((plain, digest))
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], StoredRefusal> {
        let (head, rest) = self
            .rest
            .split_at_checked(n)
            .ok_or(StoredRefusal::Truncated)?;
        self.rest = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], StoredRefusal> {
        self.take(N)?
            .try_into()
            .map_err(|_| StoredRefusal::Truncated)
    }
    fn byte(&mut self) -> Result<u8, StoredRefusal> {
        let [b] = self.array::<1>()?;
        Ok(b)
    }
    fn u32(&mut self) -> Result<u32, StoredRefusal> {
        Ok(u32::from_be_bytes(self.array::<4>()?))
    }
    fn f64(&mut self) -> Result<f64, StoredRefusal> {
        Ok(f64::from_bits(u64::from_be_bytes(self.array::<8>()?)))
    }
    /// A count, refused when the entries it declares, at their fewest
    /// bytes, cannot fit in what is left.
    fn count(&mut self, min_each: usize) -> Result<usize, StoredRefusal> {
        self.bounded(min_each, usize::MAX)
    }
    /// A count, refused as `count` is, then as `TooLarge` over `max`.
    fn bounded(&mut self, min_each: usize, max: usize) -> Result<usize, StoredRefusal> {
        let n = usize::try_from(self.u32()?).map_err(|_| StoredRefusal::Truncated)?;
        match n.checked_mul(min_each) {
            Some(need) if need <= self.rest.len() => {}
            _ => return Err(StoredRefusal::Truncated),
        }
        if n > max {
            return Err(StoredRefusal::TooLarge);
        }
        Ok(n)
    }
    fn text(&mut self) -> Result<&'a str, StoredRefusal> {
        let n = self.count(1)?;
        core::str::from_utf8(self.take(n)?).map_err(|_| StoredRefusal::NotUtf8)
    }
    fn source(&mut self) -> Result<SourceId, StoredRefusal> {
        SourceId::new(self.text()?).map_err(|_| StoredRefusal::InvalidSource)
    }
    fn optional(&mut self) -> Result<Option<SourceId>, StoredRefusal> {
        match self.byte()? {
            ABSENT => Ok(None),
            PRESENT => self.source().map(Some),
            _ => Err(StoredRefusal::UnknownTag),
        }
    }
    /// The next id of an ascending list: equal to the last is a duplicate,
    /// below it is out of order.
    fn next_id(&mut self, last: &mut Option<CommentId>) -> Result<CommentId, StoredRefusal> {
        let id = CommentId::new(self.u32()?);
        check_order(id, last)?;
        Ok(id)
    }
    fn ids(&mut self, max: usize) -> Result<Vec<CommentId>, StoredRefusal> {
        let n = self.bounded(ID_BYTES, max)?;
        let mut ids = Vec::with_capacity(n);
        let mut last = None;
        for _ in 0..n {
            ids.push(self.next_id(&mut last)?);
        }
        Ok(ids)
    }
}

fn check_order(id: CommentId, last: &mut Option<CommentId>) -> Result<(), StoredRefusal> {
    match *last {
        Some(prev) if prev == id => return Err(StoredRefusal::DuplicateId),
        Some(prev) if prev > id => return Err(StoredRefusal::OutOfOrder),
        _ => {}
    }
    *last = Some(id);
    Ok(())
}
