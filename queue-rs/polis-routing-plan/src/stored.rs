//! The plan's stored form: one built plan as canonical bytes, and the reader
//! that validates those bytes and rebuilds the plan.
//!
//! The bytes are the plan, not the math result it was built from: the rule's
//! canonical plain text and its SHA-256, the variant, the source id its
//! receipts name, and what the variant's draw reads. One plan has exactly one
//! stored form, so two jobs that build the same plan store the same bytes and
//! a digest of the bytes names the plan. The README's section "The stored
//! form" gives the layout field by field.
//!
//! The reader evaluates no rule: it checks the bytes, the rule's spelling and
//! digest, and rebuilds the plan through the same constructors a build uses.
//! For stored weights and uniform it yields a `Plan` whose draw is the built
//! plan's own function. For the floor it validates and holds the parts; their
//! draw arrives with the crate that holds only the draw.
//!
//! Nothing here reads a clock, a file, the network or the environment, and no
//! participant id is written: a plan holds comment ids and source ids only.

use crate::plan::{
    Fallback, MAX_EXCLUDE_META_COMMENTS, MAX_PLAN_CANDIDATES, Plan, PlanDraw, PlanKind, RuleConfig,
    rule_text_digest,
};
use core::cmp::Ordering;
use polis_routing_equation::{
    BaseCounts, CommentId, FloorParams, FloorPlan, MetaPolicy, ParamSet, SourceId, StoredWeight,
    StoredWeights, WEIGHT_CEILING, WeightProvenance,
};

/// The format name every stored plan begins with. A later layout gets a new
/// name; the reader refuses every name but this one.
pub const STORED_FORMAT: &str = "routing-plan-stored/1";

const KIND_STORED_WEIGHTS: u8 = 0;
const KIND_UNIFORM: u8 = 1;
const KIND_FLOOR: u8 = 2;

const ABSENT: u8 = 0;
const PRESENT: u8 = 1;

/// The stored map's provenance: the math engine's stored
/// `comment-priorities`, the only one a plan's map has (a build reads the map
/// from the math result).
const PROVENANCE_MATH_ENGINE_STORED: u8 = 0;
/// Written for any other provenance, which no plan this crate builds holds;
/// the reader refuses it, so it can never be read back as the first.
const PROVENANCE_OTHER: u8 = 0xff;

const WEIGHT_NUMBER: u8 = 0;
const WEIGHT_NULL: u8 = 1;
const WEIGHT_FALSE: u8 = 2;

const COUNTS_PREVIOUS: u8 = 0;
const COUNTS_LATEST: u8 = 1;

/// The fewest bytes one entry of each list takes, so that a count is checked
/// against what is left before anything is allocated for it.
const ID_BYTES: usize = 4;
const STORED_ENTRY_MIN: usize = ID_BYTES + 1;
const SCORED_ENTRY: usize = ID_BYTES + 8;
const TEXT_MIN: usize = 4;

/// The longest rule text the reader accepts. Every rule this crate builds
/// spells itself in far fewer bytes (a test holds that); the reader refuses
/// a longer one as `TooLarge` before hashing it.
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

/// The largest stored form the reader accepts, in bytes: the longest header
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

/// Why bytes are not a stored plan. Closed, and no variant carries a comment
/// id or any of the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoredRefusal {
    /// The bytes do not begin with `STORED_FORMAT`.
    UnknownFormat,
    /// The bytes end before a field they declare.
    Truncated,
    /// Bytes remain after the last field.
    TrailingBytes,
    /// A text field that is not UTF-8.
    NotUtf8,
    /// The digest is not the SHA-256 of the rule text stored with it.
    RuleDigestMismatch,
    /// The rule text is not a rule this crate builds, in its one spelling.
    InvalidRule,
    /// A variant byte this format does not name.
    UnknownKind,
    /// The variant is not the one the rule draws with.
    KindNotRule,
    /// A source id the library does not admit.
    InvalidSource,
    /// A presence, weight or count-policy byte this format does not name.
    UnknownTag,
    /// A stored map whose provenance is not the math engine's stored map.
    UnsupportedProvenance,
    /// Comment ids not in ascending order.
    OutOfOrder,
    /// A comment id given twice in one list.
    DuplicateId,
    /// A weight that is not finite, or a floor weight outside the library's
    /// range.
    InvalidWeight,
    /// The floor share stored is not the rule's, bit for bit.
    FloorShareMismatch,
    /// Base counts under a policy the rule does not read.
    BaseCountsMismatch,
    /// Terms composed with the weights: no rule this crate builds has any.
    Terms,
    /// A comment both scored and unscored, or scored or unscored and also
    /// excluded.
    OverlappingSets,
    /// More than a build makes: bytes longer than `MAX_STORED_BYTES`, a rule
    /// text longer than `MAX_STORED_RULE_TEXT`, a map of more than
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
    fn of(plan: &FloorPlan) -> Self {
        let w = plan.weights();
        Self {
            params: *plan.params(),
            base_counts: w.base_counts().clone(),
            current_extremity: w.current_extremity().clone(),
            current_groups: w.current_groups().cloned(),
            term_source: w.term_source().cloned(),
            terms: w.terms().iter().map(|t| t.to_plain()).collect(),
            scored: w.scored().map(|(id, s)| (id, s.weight().get())).collect(),
            unscored: w.unscored().collect(),
            excluded: w.excluded().collect(),
            meta: plan.meta_ids().collect(),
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

    fn write(&self, w: &mut Writer) {
        w.f64(self.params.floor_share());
        match &self.base_counts {
            BaseCounts::Previous(s) => {
                w.byte(COUNTS_PREVIOUS);
                w.text(s.as_str());
            }
            BaseCounts::Latest(s) => {
                w.byte(COUNTS_LATEST);
                w.text(s.as_str());
            }
        }
        w.text(self.current_extremity.as_str());
        w.optional(self.current_groups.as_ref());
        w.optional(self.term_source.as_ref());
        w.len(self.terms.len());
        for t in &self.terms {
            w.text(t);
        }
        w.len(self.scored.len());
        for (id, weight) in &self.scored {
            w.id(*id);
            w.f64(*weight);
        }
        w.ids(&self.unscored);
        w.ids(&self.excluded);
        w.ids(&self.meta);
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

#[derive(Clone, Debug, PartialEq)]
enum Body {
    /// Stored weights or uniform: the plan itself.
    Plan(Plan),
    /// The floor's parts and the source its receipts name.
    Floor {
        floor: StoredFloor,
        source: SourceId,
    },
}

/// A plan read back from its stored form.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredPlan {
    rule: RuleConfig,
    digest: [u8; 32],
    body: Body,
}

impl StoredPlan {
    /// Validates the bytes and rebuilds the plan. Refused, never repaired:
    /// any format name but `STORED_FORMAT`, a rule text that is not a rule
    /// this crate builds in its one spelling, a digest that is not that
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
        let name_len = usize::from(r.byte().map_err(|_| StoredRefusal::UnknownFormat)?);
        let name = r.take(name_len).map_err(|_| StoredRefusal::UnknownFormat)?;
        if name != STORED_FORMAT.as_bytes() {
            return Err(StoredRefusal::UnknownFormat);
        }
        let plain = r.text()?;
        if plain.len() > MAX_STORED_RULE_TEXT {
            return Err(StoredRefusal::TooLarge);
        }
        let digest: [u8; 32] = r.array::<32>()?;
        // `RuleConfig::digest` of the rule the text parses to: the text is
        // its one spelling, so its digest is this text's.
        if digest != rule_text_digest(plain) {
            return Err(StoredRefusal::RuleDigestMismatch);
        }
        let set = ParamSet::from_plain(plain).map_err(|_| StoredRefusal::InvalidRule)?;
        let policy = set.rule().count_policy().map(|p| p.name());
        let rule = RuleConfig::parse(plain, policy).map_err(|_| StoredRefusal::InvalidRule)?;
        let kind = r.byte()?;
        let expected = match rule {
            RuleConfig::StoredWeights1 => KIND_STORED_WEIGHTS,
            RuleConfig::Uniform1 => KIND_UNIFORM,
            RuleConfig::SymmetricGicFloor2(_) => KIND_FLOOR,
        };
        if kind > KIND_FLOOR {
            return Err(StoredRefusal::UnknownKind);
        }
        if kind != expected {
            return Err(StoredRefusal::KindNotRule);
        }
        let source = r.source()?;
        let body = match rule {
            RuleConfig::Uniform1 => Body::Plan(Plan::uniform_from_parts(source)),
            RuleConfig::StoredWeights1 => {
                let (map, entries) = match r.byte()? {
                    ABSENT => (None, 0),
                    PRESENT => {
                        let (map, n) = read_map(&mut r)?;
                        (Some(map), n)
                    }
                    _ => return Err(StoredRefusal::UnknownTag),
                };
                Body::Plan(Plan::stored_weights_from_parts(map, entries, source))
            }
            RuleConfig::SymmetricGicFloor2(params) => Body::Floor {
                floor: StoredFloor::read(&mut r, params)?,
                source,
            },
        };
        if !r.rest.is_empty() {
            return Err(StoredRefusal::TrailingBytes);
        }
        Ok(StoredPlan { rule, digest, body })
    }

    /// The stored form again: the bytes this plan was read from.
    pub fn to_stored(&self) -> Vec<u8> {
        match &self.body {
            Body::Plan(plan) => plan.to_stored(),
            Body::Floor { floor, source } => {
                let mut w = Writer(Vec::new());
                w.header(&self.rule, KIND_FLOOR, source);
                floor.write(&mut w);
                w.0
            }
        }
    }

    pub fn rule(&self) -> &RuleConfig {
        &self.rule
    }
    /// The rule's digest as stored: `RuleConfig::digest` of `rule()`.
    pub fn rule_digest(&self) -> &[u8; 32] {
        &self.digest
    }
    pub fn kind(&self) -> PlanKind {
        match &self.body {
            Body::Plan(p) => p.kind(),
            Body::Floor { .. } => PlanKind::Floor,
        }
    }
    /// The source id every receipt of this plan names.
    pub fn source(&self) -> &SourceId {
        match &self.body {
            Body::Plan(p) => p.source(),
            Body::Floor { source, .. } => source,
        }
    }
    /// The plan, for stored weights and uniform; `None` for the floor.
    pub fn plan(&self) -> Option<&Plan> {
        match &self.body {
            Body::Plan(p) => Some(p),
            Body::Floor { .. } => None,
        }
    }
    pub fn into_plan(self) -> Option<Plan> {
        match self.body {
            Body::Plan(p) => Some(p),
            Body::Floor { .. } => None,
        }
    }
    /// The floor's parts; `None` for the other variants.
    pub fn floor(&self) -> Option<&StoredFloor> {
        match &self.body {
            Body::Floor { floor, .. } => Some(floor),
            Body::Plan(_) => None,
        }
    }

    /// Draws as the plan built from the same read draws: for stored weights
    /// and uniform it is `Plan::draw` itself. `None` for the floor, whose
    /// draw over stored parts is not in this crate yet.
    pub fn draw(&self, sql_candidates: &[i32], unit: f64) -> Option<Result<PlanDraw, Fallback>> {
        self.plan().map(|p| p.draw(sql_candidates, unit))
    }
}

impl Plan {
    /// The plan's stored form (format `STORED_FORMAT`): canonical bytes that
    /// `StoredPlan::read` validates and rebuilds. The same plan always gives
    /// the same bytes.
    pub fn to_stored(&self) -> Vec<u8> {
        let mut w = Writer(Vec::new());
        match self.floor() {
            Some(floor) => {
                let rule = RuleConfig::SymmetricGicFloor2(*floor.params());
                w.header(&rule, KIND_FLOOR, self.source());
                StoredFloor::of(floor).write(&mut w);
            }
            None if self.kind() == PlanKind::Uniform => {
                w.header(&RuleConfig::Uniform1, KIND_UNIFORM, self.source());
            }
            None => {
                w.header(
                    &RuleConfig::StoredWeights1,
                    KIND_STORED_WEIGHTS,
                    self.source(),
                );
                match self.stored() {
                    None => w.byte(ABSENT),
                    Some(map) => {
                        w.byte(PRESENT);
                        write_map(&mut w, map);
                    }
                }
            }
        }
        w.0
    }
}

fn write_map(w: &mut Writer, map: &StoredWeights) {
    w.text(map.source().as_str());
    w.byte(match map.provenance() {
        WeightProvenance::MathEngineStored => PROVENANCE_MATH_ENGINE_STORED,
        _ => PROVENANCE_OTHER,
    });
    w.len(map.entries().count());
    for (id, weight) in map.entries() {
        w.id(id);
        match weight {
            StoredWeight::Number(x) => {
                w.byte(WEIGHT_NUMBER);
                w.f64(x);
            }
            StoredWeight::Null => w.byte(WEIGHT_NULL),
            StoredWeight::False => w.byte(WEIGHT_FALSE),
        }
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

/// Big-endian, length-prefixed writing. A length past `u32::MAX` (far
/// beyond any plan's bounds) is written saturated, which the reader refuses.
struct Writer(Vec<u8>);

impl Writer {
    fn byte(&mut self, b: u8) {
        self.0.push(b);
    }
    fn u32(&mut self, n: u32) {
        self.0.extend_from_slice(&n.to_be_bytes());
    }
    fn len(&mut self, n: usize) {
        self.u32(u32::try_from(n).unwrap_or(u32::MAX));
    }
    fn f64(&mut self, x: f64) {
        self.0.extend_from_slice(&x.to_bits().to_be_bytes());
    }
    fn id(&mut self, id: CommentId) {
        self.u32(id.get());
    }
    fn text(&mut self, s: &str) {
        self.len(s.len());
        self.0.extend_from_slice(s.as_bytes());
    }
    fn optional(&mut self, s: Option<&SourceId>) {
        match s {
            None => self.byte(ABSENT),
            Some(s) => {
                self.byte(PRESENT);
                self.text(s.as_str());
            }
        }
    }
    fn ids(&mut self, ids: &[CommentId]) {
        self.len(ids.len());
        for id in ids {
            self.id(*id);
        }
    }
    fn header(&mut self, rule: &RuleConfig, kind: u8, source: &SourceId) {
        self.byte(u8::try_from(STORED_FORMAT.len()).unwrap_or(u8::MAX));
        self.0.extend_from_slice(STORED_FORMAT.as_bytes());
        self.text(&rule.to_plain());
        self.0.extend_from_slice(&rule.digest());
        self.byte(kind);
        self.text(source.as_str());
    }
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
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
        match *last {
            Some(prev) if prev == id => return Err(StoredRefusal::DuplicateId),
            Some(prev) if prev > id => return Err(StoredRefusal::OutOfOrder),
            _ => {}
        }
        *last = Some(id);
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
