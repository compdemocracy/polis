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
//! The writer is here, beside the build it writes from. The reader is in
//! `polis-routing-draw` (`polis_routing_draw::stored`), so that a program
//! that only loads and draws (the web side) reads the bytes without a
//! dependency that can compute a weight; this file wraps what it reads into
//! this crate's `Plan` for stored weights and uniform, through the same
//! constructors a build uses, so their `draw` is the built plan's own
//! function. For the floor it holds the draw crate's plan, whose draw is the
//! built plan's over the stored parts.
//!
//! Nothing here reads a clock, a file, the network or the environment, and no
//! participant id is written: a plan holds comment ids and source ids only.

use crate::plan::{Fallback, PairPlan, Plan, PlanDraw, PlanKind, RuleConfig};
use polis_routing_draw::stored::{self as reader, StoredBody, StoredRule, layout::*};
use polis_routing_equation::{
    BaseCounts, CommentId, FloorPlan, SourceId, StoredWeight, StoredWeights, WeightProvenance,
};

pub use polis_routing_draw::stored::{
    MAX_STORED_BYTES, MAX_STORED_RULE_TEXT, STORED_FORMAT, StoredFloor, StoredRefusal,
};

impl From<StoredRule> for RuleConfig {
    fn from(rule: StoredRule) -> Self {
        match rule {
            StoredRule::StoredWeights1 => RuleConfig::StoredWeights1,
            StoredRule::Uniform1 => RuleConfig::Uniform1,
            StoredRule::SymmetricGicFloor2(p) => RuleConfig::SymmetricGicFloor2(p),
        }
    }
}

/// The parts the floor's draw and receipt read, from a built floor plan.
fn stored_floor_of(plan: &FloorPlan) -> StoredFloor {
    let w = plan.weights();
    StoredFloor::from_built_parts(
        *plan.params(),
        w.base_counts().clone(),
        w.current_extremity().clone(),
        w.current_groups().cloned(),
        w.term_source().cloned(),
        w.terms().iter().map(|t| t.to_plain()).collect(),
        w.scored().map(|(id, s)| (id, s.weight().get())).collect(),
        w.unscored().collect(),
        w.excluded().collect(),
        plan.meta_ids().collect(),
    )
}

fn write_floor(floor: &StoredFloor, w: &mut Writer) {
    w.f64(floor.floor_share());
    match floor.base_counts() {
        BaseCounts::Previous(s) => {
            w.byte(COUNTS_PREVIOUS);
            w.text(s.as_str());
        }
        BaseCounts::Latest(s) => {
            w.byte(COUNTS_LATEST);
            w.text(s.as_str());
        }
    }
    w.text(floor.current_extremity().as_str());
    w.optional(floor.current_groups());
    w.optional(floor.term_source());
    w.len(floor.terms().len());
    for t in floor.terms() {
        w.text(t);
    }
    w.len(floor.scored().len());
    for (id, weight) in floor.scored() {
        w.id(*id);
        w.f64(*weight);
    }
    w.ids(floor.unscored());
    w.ids(floor.excluded());
    w.ids(floor.meta());
}

#[derive(Clone, Debug, PartialEq)]
enum Body {
    /// Stored weights or uniform: the plan itself.
    Plan(Plan),
    /// The floor, as the draw crate read it.
    Floor(reader::StoredPlan),
}

/// A plan read back from its stored form.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredPlan {
    rule: RuleConfig,
    digest: [u8; 32],
    body: Body,
}

impl StoredPlan {
    /// Validates the bytes and rebuilds the plan, with the draw crate's
    /// reader (`polis_routing_draw::stored::StoredPlan::read`, which refuses
    /// exactly as documented there): stored weights and uniform become this
    /// crate's `Plan` through the constructors a build uses; the floor stays
    /// as the draw crate holds it.
    pub fn read(bytes: &[u8]) -> Result<StoredPlan, StoredRefusal> {
        let read = reader::StoredPlan::read(bytes)?;
        let (rule, digest) = ((*read.rule()).into(), *read.rule_digest());
        let body = match read.body() {
            StoredBody::StoredWeights { map, entries } => Body::Plan(
                Plan::stored_weights_from_parts(map.clone(), *entries, read.source().clone()),
            ),
            StoredBody::Uniform => Body::Plan(Plan::uniform_from_parts(read.source().clone())),
            StoredBody::Floor(_) => Body::Floor(read),
        };
        Ok(StoredPlan { rule, digest, body })
    }

    /// The stored form again: the bytes this plan was read from.
    pub fn to_stored(&self) -> Vec<u8> {
        match &self.body {
            Body::Plan(plan) => plan.to_stored(),
            Body::Floor(read) => {
                let mut w = Writer(Vec::new());
                w.header(&self.rule, KIND_FLOOR, read.source());
                if let Some(floor) = read.floor() {
                    write_floor(floor, &mut w);
                }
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
            Body::Floor(_) => PlanKind::Floor,
        }
    }
    /// The source id every receipt of this plan names.
    pub fn source(&self) -> &SourceId {
        match &self.body {
            Body::Plan(p) => p.source(),
            Body::Floor(read) => read.source(),
        }
    }
    /// The plan, for stored weights and uniform; `None` for the floor.
    pub fn plan(&self) -> Option<&Plan> {
        match &self.body {
            Body::Plan(p) => Some(p),
            Body::Floor(_) => None,
        }
    }
    pub fn into_plan(self) -> Option<Plan> {
        match self.body {
            Body::Plan(p) => Some(p),
            Body::Floor(_) => None,
        }
    }
    /// The floor's parts; `None` for the other variants.
    pub fn floor(&self) -> Option<&StoredFloor> {
        match &self.body {
            Body::Floor(read) => read.floor(),
            Body::Plan(_) => None,
        }
    }

    /// Draws as the plan built from the same read draws, with the same
    /// receipt: for stored weights and uniform it is `Plan::draw` itself, for
    /// the floor the draw crate's draw over the stored parts.
    pub fn draw(&self, sql_candidates: &[i32], unit: f64) -> Result<PlanDraw, Fallback> {
        match &self.body {
            Body::Plan(plan) => plan.draw(sql_candidates, unit),
            Body::Floor(read) => read.draw(sql_candidates, unit),
        }
    }
}

impl PairPlan {
    /// Read back under the same registry rule and capture as the build.
    pub fn read(
        bytes: &[u8],
        source: &SourceId,
        resolve_rule: impl FnOnce(&str) -> Option<(u32, f64)>,
    ) -> Result<Self, StoredRefusal> {
        reader::StoredPair::read(bytes, source, resolve_rule).map(Self)
    }

    /// The exact size to reserve for the output, including the header.
    pub fn stored_len(&self) -> usize {
        crate::measure::pair_bytes(self.pair())
    }

    pub fn to_stored(&self) -> Vec<u8> {
        let plan = self.pair();
        let mut w = Writer(Vec::with_capacity(self.stored_len()));
        w.write_header(
            reader::PAIR_FORMAT,
            plan.plain(),
            plan.rule_digest(),
            KIND_PAIR,
            plan.source(),
        );
        w.len(plan.scores().len());
        for &(id, early, later) in plan.scores() {
            w.id(id);
            w.f64(early);
            w.f64(later);
        }
        w.0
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
                write_floor(&stored_floor_of(floor), &mut w);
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
        self.write_header(
            STORED_FORMAT,
            &rule.to_plain(),
            &rule.digest(),
            kind,
            source,
        );
    }
    fn write_header(
        &mut self,
        format: &str,
        plain: &str,
        digest: &[u8; 32],
        kind: u8,
        source: &SourceId,
    ) {
        self.byte(u8::try_from(format.len()).unwrap_or(u8::MAX));
        self.0.extend_from_slice(format.as_bytes());
        self.text(plain);
        self.0.extend_from_slice(digest);
        self.byte(kind);
        self.text(source.as_str());
    }
}
