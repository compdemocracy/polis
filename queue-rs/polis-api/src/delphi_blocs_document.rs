//! Wire-only schema for the stored blocs document. This module never computes a set.
use super::contract::Refused;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VoteChoice {
    Agree,
    Disagree,
    Pass,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rule {
    pub version: String,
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
    pub tie_order: String,
    pub pair_denominator: String,
    pub display_denominator: String,
}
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TopicMembership {
    pub level: usize,
    pub cluster: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub id: i64,
    pub label: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatementSet {
    pub schema: String,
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoteCounts {
    pub agree: usize,
    pub disagree: usize,
    pub pass: usize,
    pub missing: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatementView {
    pub id: i64,
    pub text: String,
    pub position: [f64; 2],
    pub topics: Vec<TopicMembership>,
    pub counts: VoteCounts,
    pub groups: Vec<(Option<i64>, VoteCounts)>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    ConsistentFor,
    ConsistentAgainst,
    Mixed,
    TooFew,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Classes {
    pub consistent_for: usize,
    pub consistent_against: usize,
    pub mixed: usize,
    pub too_few: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Expected {
    pub consistent_for: f64,
    pub consistent_against: f64,
    pub mixed: f64,
    pub too_few: f64,
    pub every_time_share: Option<f64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupCounts {
    pub group: Option<i64>,
    pub people: usize,
    pub counts: Classes,
    pub expected: Expected,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcrossGroups {
    pub larger_side: Class,
    pub shares: Vec<(i64, Option<f64>)>,
    pub smallest_to_largest: Option<f64>,
    pub supported: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DrawingPerson {
    pub index: usize,
    pub group: Option<i64>,
    pub position: Option<[f64; 2]>,
    /// Aligned to document.drawing_statements. None is missing; pass stays pass.
    pub votes: Vec<Option<VoteChoice>>,
    pub classes: Vec<Class>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceState {
    PassingSets,
    MeasuredZero,
    InsufficientEvidence,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_created_at: Option<String>,
    #[serde(skip)]
    pub digest: String,
    #[serde(default)]
    pub withheld_sets: usize,
    pub schema: String,
    pub code_sha256: String,
    pub rule: Rule,
    pub source: Source,
    pub counts: Counts,
    pub evidence: EvidenceState,
    pub reason: String,
    pub method: String,
    pub cosine_cutoff: Option<f64>,
    pub groups: Vec<Group>,
    pub statements: Vec<StatementView>,
    pub topic_sets: Vec<StatementSet>,
    pub sets: Vec<Bloc>,
    pub introductory_statements: [Option<i64>; 2],
    pub geometry: String,
    pub drawing_statements: Vec<i64>,
    pub drawing: Vec<DrawingPerson>,
}

fn require(ok: bool) -> Result<(), Refused> {
    if ok { Ok(()) } else { Err(Refused::Unreadable) }
}
fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn total(c: &Classes) -> Option<usize> {
    c.consistent_for
        .checked_add(c.consistent_against)?
        .checked_add(c.mixed)?
        .checked_add(c.too_few)
}
fn votes(c: &VoteCounts) -> Option<usize> {
    c.agree
        .checked_add(c.disagree)?
        .checked_add(c.pass)?
        .checked_add(c.missing)
}
fn expected(c: &Expected) -> bool {
    [c.consistent_for, c.consistent_against, c.mixed, c.too_few]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.)
        && c.every_time_share
            .is_none_or(|v| v.is_finite() && (0. ..=1.).contains(&v))
}

pub fn decode(bytes: &[u8]) -> Result<Document, Refused> {
    if bytes.len() > 1024 * 1024 {
        return Err(Refused::TooLarge);
    }
    let mut d: Document = serde_json::from_slice(bytes).map_err(|_| Refused::Unreadable)?;
    d.digest = format!("{:x}", Sha256::digest(bytes));
    require(
        d.schema == "polis-blocs/1" && d.rule.version == "blocs-rules/1" && d.withheld_sets == 0,
    )?;
    for hash in [
        &d.code_sha256,
        &d.source.artifact_sha256,
        &d.source.embedding_sha256,
        &d.source.input_sha256,
    ] {
        require(digest(hash))?;
    }
    require(uuid::Uuid::parse_str(&d.source.run).is_ok())?;
    let n = d.counts.analysis_people;
    require(d.statements.len() <= 10_000 && d.drawing.len() <= 1_600 && d.sets.len() <= 1_000)?;
    require(
        d.counts.drawn_people == d.drawing.len()
            && d.drawing.len() <= n
            && n <= d.counts.captured_people
            && d.counts.captured_people <= d.counts.conversation_people
            && d.counts
                .grouped_people
                .checked_add(d.counts.ungrouped_people)
                == Some(n)
            && d.counts.visible_statements == d.statements.len()
            && d.counts.analysis_statements <= d.statements.len()
            && d.statements.len() <= d.counts.submitted_statements,
    )?;
    let groups: BTreeSet<_> = d.groups.iter().map(|g| g.id).collect();
    require(groups.len() == d.groups.len())?;
    let known_group = |g: Option<i64>| g.is_none_or(|id| groups.contains(&id));
    let ids: BTreeSet<_> = d.statements.iter().map(|s| s.id).collect();
    require(
        ids.len() == d.statements.len()
            && ids.iter().all(|id| i32::try_from(*id).is_ok() && *id >= 0),
    )?;
    let refs = |v: &[i64]| {
        v.iter().all(|id| ids.contains(id)) && v.iter().collect::<BTreeSet<_>>().len() == v.len()
    };
    let text_by_id: BTreeMap<_, _> = d.statements.iter().map(|s| (s.id, &s.text)).collect();
    for s in &d.statements {
        require(s.position.iter().all(|v| v.is_finite()) && votes(&s.counts) == Some(n))?;
        let mut sum = [0usize; 4];
        let mut seen = BTreeSet::new();
        for (group, c) in &s.groups {
            require(known_group(*group) && seen.insert(*group))?;
            for (i, v) in [c.agree, c.disagree, c.pass, c.missing].iter().enumerate() {
                sum[i] = sum[i].checked_add(*v).ok_or(Refused::Unreadable)?;
            }
        }
        require(
            sum == [
                s.counts.agree,
                s.counts.disagree,
                s.counts.pass,
                s.counts.missing,
            ],
        )?;
    }
    let check_selector = |s: &StatementSet| -> Result<(), Refused> {
        require(
            s.schema == "polis-statement-set/1"
                && refs(&s.ids)
                && s.ids.windows(2).all(|w| w[0] < w[1])
                && s.source_run == d.source.run
                && s.source_selection == d.source.selection
                && s.parameters.values().all(|v| v.is_finite()),
        )?;
        let mut h = Sha256::new();
        h.update(b"polis-statement-set/1\0");
        for id in &s.ids {
            h.update(id.to_be_bytes());
        }
        require(s.sha256 == format!("{:x}", h.finalize()))
    };
    for s in &d.topic_sets {
        check_selector(s)?;
    }
    for b in &d.sets {
        check_selector(&b.selector)?;
        require(
            refs(&b.core)
                && b.core.len() >= 3
                && b.core.len() <= 10
                && b.orientations.len() == b.core.len()
                && b.orientations
                    .iter()
                    .all(|v| !matches!(v, VoteChoice::Pass))
                && refs(&b.excluded_neighbours)
                && b.core
                    .iter()
                    .chain(&b.excluded_neighbours)
                    .all(|id| b.selector.ids.contains(id))
                && b.core.contains(&b.heading_statement)
                && text_by_id
                    .get(&b.heading_statement)
                    .is_some_and(|text| **text == b.heading)
                && total(&b.counts) == Some(n)
                && expected(&b.expected),
        )?;
        require(
            [
                b.held_out_pair_agreement,
                b.null_pair_agreement,
                b.held_out_excess,
                b.minimum_signed_correlation,
            ]
            .iter()
            .all(|v| v.is_finite()),
        )?;
        require(b.validation.len() == 8)?;
        for v in &b.validation {
            require(
                refs(&v.selected)
                    && refs(&v.core)
                    && v.orientations.len() == v.core.len()
                    && [
                        v.signal_gain,
                        v.signal_standard_error,
                        v.pair_agreement,
                        v.null_pair_agreement,
                    ]
                    .iter()
                    .all(|v| v.is_finite()),
            )?;
        }
        let mut sum = [0usize; 4];
        let mut seen = BTreeSet::new();
        for g in &b.groups {
            require(
                known_group(g.group)
                    && seen.insert(g.group)
                    && total(&g.counts) == Some(g.people)
                    && expected(&g.expected),
            )?;
            for (i, v) in [
                g.counts.consistent_for,
                g.counts.consistent_against,
                g.counts.mixed,
                g.counts.too_few,
            ]
            .iter()
            .enumerate()
            {
                sum[i] = sum[i].checked_add(*v).ok_or(Refused::Unreadable)?;
            }
        }
        require(
            sum == [
                b.counts.consistent_for,
                b.counts.consistent_against,
                b.counts.mixed,
                b.counts.too_few,
            ],
        )?;
        require(
            b.across_groups.shares.iter().all(|(g, v)| {
                groups.contains(g) && v.is_none_or(|v| v.is_finite() && (0. ..=1.).contains(&v))
            }) && b
                .across_groups
                .smallest_to_largest
                .is_none_or(|v| v.is_finite() && (0. ..=1.).contains(&v)),
        )?;
    }
    require(
        refs(&d.drawing_statements)
            && d.introductory_statements
                .iter()
                .flatten()
                .all(|id| ids.contains(id)),
    )?;
    let mut indices = BTreeSet::new();
    for p in &d.drawing {
        require(
            indices.insert(p.index)
                && p.index < d.drawing.len()
                && known_group(p.group)
                && p.position.is_none_or(|xy| xy.iter().all(|v| v.is_finite()))
                && p.votes.len() == d.drawing_statements.len()
                && p.classes.len() == d.sets.len(),
        )?;
    }
    require(matches!(d.evidence, EvidenceState::PassingSets) != d.sets.is_empty())?;
    Ok(d)
}

impl Document {
    /// Whole affected sets disappear. All remaining counts still describe the capture.
    pub fn for_reader(&self, hidden: &BTreeSet<i32>) -> Self {
        let mut d = self.clone();
        let visible = |id: &i64| !hidden.contains(&(*id as i32));
        let kept: Vec<_> = d
            .sets
            .iter()
            .enumerate()
            .filter(|(_, b)| b.core.iter().all(visible))
            .map(|(i, _)| i)
            .collect();
        d.withheld_sets = d.sets.len() - kept.len();
        d.sets = kept.iter().map(|i| d.sets[*i].clone()).collect();
        for b in &mut d.sets {
            b.excluded_neighbours.retain(visible);
            b.selector.ids.retain(visible);
            // Training diagnostics can contain now-hidden neighbours; they are not reader data.
            b.validation.clear();
        }
        d.topic_sets.clear();
        let columns: Vec<_> = d
            .drawing_statements
            .iter()
            .enumerate()
            .filter(|(_, id)| visible(id))
            .map(|(i, _)| i)
            .collect();
        d.drawing_statements.retain(visible);
        for p in &mut d.drawing {
            p.classes = kept.iter().map(|i| p.classes[*i].clone()).collect();
            p.votes = columns.iter().map(|i| p.votes[*i]).collect();
        }
        if d.withheld_sets > 0 {
            d.introductory_statements = [None, None];
        }
        for id in &mut d.introductory_statements {
            if id.as_ref().is_some_and(|id| !visible(id)) {
                *id = None;
            }
        }
        d.statements.retain(|s| visible(&s.id));
        d
    }
}
