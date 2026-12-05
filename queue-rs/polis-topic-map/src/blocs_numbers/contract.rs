//! Versioned, private capture and public document types. No I/O lives here.
use super::*;

pub const INPUT_SCHEMA: &str = "polis-blocs.inputs/1";
pub const SCHEMA: &str = "polis-blocs/1";
pub const MAX_ATOM_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
pub const MAX_STATEMENTS: usize = 10_000;
pub const MAX_PAIRS: usize = 1_000_000;
pub const MAX_ELIGIBLE_STATEMENTS: usize = 1_000;
pub const MAX_CELLS: usize = 2_000_000;
pub const MAX_DRAW: usize = 1_600;

/// Immutable recipe. Callers cannot weaken thresholds or skip repeats.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Rule {
    pub version: &'static str,
    pub minimum_observed: usize,
    pub minimum_variance: f64,
    pub minimum_neighbours: usize,
    pub maximum_set: usize,
    pub near_copy_cosine: f64,
    pub minimum_core: usize,
    pub minimum_signed_correlation: f64,
    pub minimum_pair_people: usize,
    pub minimum_display_people: usize,
    pub minimum_excess: f64,
    pub half_splits: usize,
    pub null_worlds: usize,
    pub folds: usize,
    pub cv_repeats: usize,
    pub component_grid: [usize; 8],
    pub pca_iterations: usize,
    pub pca_seed: u64,
    pub orientation_sweeps: usize,
    pub split_seed: u64,
    pub cv_seed: u64,
    pub null_seed: u64,
    pub descriptive_null_seed: u64,
    pub drawing_seed: u64,
    pub tie_order: &'static str,
    pub pair_denominator: &'static str,
    pub display_denominator: &'static str,
}

pub const RULE: Rule = Rule {
    version: "blocs-rules/1",
    minimum_observed: 50,
    minimum_variance: 0.4,
    minimum_neighbours: 4,
    maximum_set: 10,
    near_copy_cosine: 0.93,
    minimum_core: 3,
    minimum_signed_correlation: 0.15,
    minimum_pair_people: 20,
    minimum_display_people: 100,
    minimum_excess: 0.08,
    half_splits: 8,
    null_worlds: 30,
    folds: 5,
    cv_repeats: 3,
    component_grid: [3, 4, 6, 8, 12, 16, 24, 40],
    pca_iterations: 64,
    pca_seed: 42,
    orientation_sweeps: 32,
    split_seed: 21,
    cv_seed: 100,
    null_seed: 900,
    descriptive_null_seed: 10_900,
    drawing_seed: 3,
    tie_order: "ascending statement id; ascending captured person id before seeded shuffle",
    pair_denominator: "people with at least two agree/disagree votes; mean of each person's same-side pair fraction",
    display_denominator: "people with at least three agree/disagree votes; passes are observed but never sides",
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub run: String,
    pub selection: String,
    pub artifact_sha256: String,
    pub embedding_sha256: String,
    pub capture_ms: u64,
    pub math_tick: u64,
    /// Complete capture binding, verified by the future capture adapter.
    pub input_sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TopicMembership {
    pub level: usize,
    pub cluster: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Statement {
    pub id: i64,
    pub text: String,
    pub position: [f64; 2],
    pub topics: Vec<TopicMembership>,
    /// Original embedding, never the topic-map coordinates. Empty is missing.
    pub embedding: Vec<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub id: i64,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    /// Private capture key; never copied to the document.
    pub id: i64,
    pub group: Option<i64>,
}

/// Latest rows only, after the capture's timestamp/importance ranking. Identical
/// ties coalesce; conflicting ties refuse the analysis, as report capture does.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SparseVote {
    pub person: i64,
    pub statement: i64,
    pub storage_value: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capture {
    pub schema: String,
    pub source: Source,
    pub storage_agree: i32,
    pub submitted_statements: usize,
    pub conversation_people: usize,
    /// None means missing/incoherent math; Some([]) is a valid zero-group math.
    pub groups: Option<Vec<Group>>,
    pub people: Vec<Person>,
    pub statements: Vec<Statement>,
    pub votes: Vec<SparseVote>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct StatementSet {
    pub schema: &'static str,
    pub ids: Vec<i64>,
    pub sha256: String,
    pub source_run: String,
    pub source_selection: String,
    pub selector: String,
    pub version: u32,
    pub parameters: BTreeMap<String, f64>,
    pub seed: Option<i64>,
    pub topic: Option<TopicMembership>,
}

impl StatementSet {
    pub(super) fn new(
        source: &Source,
        mut ids: Vec<i64>,
        selector: &str,
        parameters: BTreeMap<String, f64>,
        topic: Option<TopicMembership>,
    ) -> Self {
        ids.sort_unstable();
        ids.dedup();
        let mut h = Sha256::new();
        h.update(b"polis-statement-set/1\0");
        for id in &ids {
            h.update(id.to_be_bytes());
        }
        Self {
            schema: "polis-statement-set/1",
            ids,
            sha256: format!("{:x}", h.finalize()),
            source_run: source.run.clone(),
            source_selection: source.selection.clone(),
            selector: selector.into(),
            version: 1,
            parameters,
            seed: None,
            topic,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    MissingPrerequisite,
    InvalidInput,
    SizeRefusal,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Refusal {
    pub kind: FailureKind,
    pub reason: String,
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}
impl std::error::Error for Refusal {}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct VoteCounts {
    pub agree: usize,
    pub disagree: usize,
    pub pass: usize,
    pub missing: usize,
}
impl VoteCounts {
    pub(super) fn add(&mut self, choice: Option<VoteChoice>) {
        match choice {
            Some(VoteChoice::Agree) => self.agree += 1,
            Some(VoteChoice::Disagree) => self.disagree += 1,
            Some(VoteChoice::Pass) => self.pass += 1,
            None => self.missing += 1,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct StatementView {
    pub id: i64,
    pub text: String,
    pub position: [f64; 2],
    pub topics: Vec<TopicMembership>,
    pub counts: VoteCounts,
    pub groups: Vec<(Option<i64>, VoteCounts)>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    ConsistentFor,
    ConsistentAgainst,
    Mixed,
    TooFew,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Classes {
    pub consistent_for: usize,
    pub consistent_against: usize,
    pub mixed: usize,
    pub too_few: usize,
}
impl Classes {
    pub fn eligible(&self) -> usize {
        self.consistent_for + self.consistent_against + self.mixed
    }
    pub(super) fn add(&mut self, class: Class) {
        match class {
            Class::ConsistentFor => self.consistent_for += 1,
            Class::ConsistentAgainst => self.consistent_against += 1,
            Class::Mixed => self.mixed += 1,
            Class::TooFew => self.too_few += 1,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Expected {
    pub consistent_for: f64,
    pub consistent_against: f64,
    pub mixed: f64,
    pub too_few: f64,
    pub every_time_share: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupCounts {
    pub group: Option<i64>,
    pub people: usize,
    pub counts: Classes,
    pub expected: Expected,
}

#[derive(Clone, Debug, Serialize)]
pub struct Validation {
    pub repeat: usize,
    pub seed: i64,
    pub training_people: usize,
    pub held_out_people: usize,
    pub selected: Vec<i64>,
    pub core: Vec<i64>,
    pub orientations: Vec<VoteChoice>,
    pub signal_components: usize,
    pub signal_gain: f64,
    pub signal_standard_error: f64,
    pub pair_people: usize,
    pub pair_agreement: f64,
    pub null_pair_agreement: f64,
    pub null_pair_people_minimum: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct AcrossGroups {
    pub larger_side: Class,
    pub shares: Vec<(i64, Option<f64>)>,
    pub smallest_to_largest: Option<f64>,
    pub supported: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Bloc {
    pub selector: StatementSet,
    pub core: Vec<i64>,
    pub excluded_neighbours: Vec<i64>,
    pub orientations: Vec<VoteChoice>,
    pub heading_statement: i64,
    pub heading: String,
    pub held_out_pair_agreement: f64,
    pub null_pair_agreement: f64,
    pub held_out_excess: f64,
    pub minimum_signed_correlation: f64,
    pub validation: Vec<Validation>,
    pub counts: Classes,
    pub expected: Expected,
    pub groups: Vec<GroupCounts>,
    pub across_groups: AcrossGroups,
}

#[derive(Clone, Debug, Serialize)]
pub struct DrawingPerson {
    pub index: usize,
    pub group: Option<i64>,
    pub position: Option<[f64; 2]>,
    /// Aligned to document.drawing_statements. None is missing; pass stays pass.
    pub votes: Vec<Option<VoteChoice>>,
    pub classes: Vec<Class>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    PassingSets,
    MeasuredZero,
    InsufficientEvidence,
}

#[derive(Clone, Debug, Serialize)]
pub struct Counts {
    pub conversation_people: usize,
    pub captured_people: usize,
    pub analysis_people: usize,
    pub grouped_people: usize,
    pub ungrouped_people: usize,
    pub latest_pairs: usize,
    pub submitted_statements: usize,
    pub visible_statements: usize,
    pub analysis_statements: usize,
    pub geometric_seeds: usize,
    pub completely_validated_seeds: usize,
    pub drawn_people: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Document {
    pub schema: &'static str,
    pub code_sha256: String,
    pub rule: Rule,
    pub source: Source,
    pub counts: Counts,
    pub evidence: Evidence,
    pub reason: String,
    pub method: &'static str,
    pub cosine_cutoff: Option<f64>,
    pub groups: Vec<Group>,
    pub statements: Vec<StatementView>,
    pub topic_sets: Vec<StatementSet>,
    pub sets: Vec<Bloc>,
    pub introductory_statements: [Option<i64>; 2],
    pub geometry: &'static str,
    pub drawing_statements: Vec<i64>,
    pub drawing: Vec<DrawingPerson>,
}
