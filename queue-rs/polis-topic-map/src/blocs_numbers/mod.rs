//! Pure, bounded blocs calculation over one immutable capture. This module is
//! deliberately not registered with a worker, route, admission or storage API.
//! It has no I/O, global state, inference calls or changes to live math.
//!
//! See README.md for the complete numerical recipe and cost bounds.
mod analysis;
mod contract;
mod numerics;
#[cfg(test)]
mod tests;

pub use crate::report_numbers::votes::{StorageConvention, VoteChoice};
use analysis::{Core, Geometry};
pub use contract::*;
use numerics::{Matrix, Pca, Random, TwoDimensional, dot, null_world};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

fn refusal(kind: FailureKind, reason: &str) -> Refusal {
    Refusal {
        kind,
        reason: reason.into(),
    }
}
fn invalid(reason: &str) -> Refusal {
    refusal(FailureKind::InvalidInput, reason)
}
fn missing(reason: &str) -> Refusal {
    refusal(FailureKind::MissingPrerequisite, reason)
}
fn size(reason: &str) -> Refusal {
    refusal(FailureKind::SizeRefusal, reason)
}

/// Hash the closed embedding rows in ID order, with explicit length framing.
/// Capture adapters must bind this digest to the pinned source's receipt, text
/// hashes and revision before calling compute; a pure function cannot verify a
/// database receipt. Model/revision names are deliberately absent from output.
pub fn embedding_digest(statements: &[Statement]) -> String {
    let mut rows: Vec<_> = statements.iter().collect();
    rows.sort_by_key(|s| s.id);
    let mut h = Sha256::new();
    h.update(b"polis-blocs.embeddings/1\0");
    for s in rows {
        h.update(s.id.to_be_bytes());
        h.update((s.embedding.len() as u64).to_be_bytes());
        for &x in &s.embedding {
            h.update(x.to_bits().to_be_bytes());
        }
    }
    format!("{:x}", h.finalize())
}

/// A stored topic is an alternative selector over visible captured statements.
/// It never infers membership from positions or voting patterns.
pub fn topic_selector(capture: &Capture, topic: TopicMembership) -> StatementSet {
    StatementSet::new(
        &capture.source,
        capture
            .statements
            .iter()
            .filter(|s| s.topics.contains(&topic))
            .map(|s| s.id)
            .collect(),
        "stored-topic",
        BTreeMap::new(),
        Some(topic),
    )
}

/// A vote-independent geometric candidate. Observation masks choose the closed
/// embedding population; no choice, variance or signal gate is consulted here.
pub fn neighbourhood_selector(c: &Capture, seed: i64) -> Result<StatementSet, Refusal> {
    let p = prepare(c)?;
    let j = p
        .statements
        .iter()
        .position(|s| s.id == seed)
        .ok_or_else(|| invalid("unknown observed seed statement"))?;
    let geometry = Geometry::new(&p.statements);
    let columns = geometry.neighbours(j, &vec![true; p.statements.len()]);
    Ok(selector(c, &p.statements, &geometry, &columns, j))
}

struct ByteLimit {
    bytes: usize,
    limit: usize,
}
impl std::io::Write for ByteLimit {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes = self.bytes.saturating_add(buf.len());
        if self.bytes > self.limit {
            return Err(std::io::Error::other("document byte limit"));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn fits(value: &impl Serialize, limit: usize) -> bool {
    serde_json::to_writer(ByteLimit { bytes: 0, limit }, value).is_ok()
}
fn digest_valid(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Producing numerical code identity, independent of any worker filesystem.
pub fn code_digest() -> String {
    let mut h = Sha256::new();
    for bytes in [
        include_bytes!("mod.rs").as_slice(),
        include_bytes!("contract.rs").as_slice(),
        include_bytes!("analysis.rs").as_slice(),
        include_bytes!("numerics.rs").as_slice(),
        include_bytes!("../../../polis-contracts/src/votes.rs").as_slice(),
    ] {
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    }
    format!("{:x}", h.finalize())
}

struct Prepared<'a> {
    statements: Vec<&'a Statement>,
    people: Vec<&'a Person>,
    groups: Vec<Group>,
    matrix: Matrix,
    pairs: usize,
    choices: BTreeMap<(i64, i64), VoteChoice>,
}
fn prepare(c: &Capture) -> Result<Prepared<'_>, Refusal> {
    if c.schema != INPUT_SCHEMA {
        return Err(invalid("input schema"));
    }
    if c.submitted_statements > MAX_STATEMENTS || c.statements.len() > MAX_STATEMENTS {
        return Err(size("submitted statement limit"));
    }
    if c.votes.len() > MAX_PAIRS || c.people.len() > MAX_CELLS {
        return Err(size("sparse input row limit"));
    }
    if c.submitted_statements < c.statements.len() || c.conversation_people < c.people.len() {
        return Err(invalid("capture totals"));
    }
    if c.source.run.is_empty()
        || c.source.selection.is_empty()
        || !digest_valid(&c.source.artifact_sha256)
        || !digest_valid(&c.source.embedding_sha256)
        || !digest_valid(&c.source.input_sha256)
    {
        return Err(missing("source binding"));
    }
    if !fits(c, MAX_ATOM_BYTES) {
        return Err(size("input atom byte limit"));
    }
    let groups = c
        .groups
        .clone()
        .ok_or_else(|| missing("coherent captured math groups"))?;
    if groups
        .len()
        .saturating_add(1)
        .saturating_mul(c.statements.len())
        > MAX_CELLS
    {
        return Err(size("statement by group count limit"));
    }
    let mut group_ids = BTreeSet::new();
    for g in &groups {
        if !group_ids.insert(g.id) {
            return Err(invalid("duplicate group"));
        }
    }
    let mut people: Vec<_> = c.people.iter().collect();
    people.sort_by_key(|p| p.id);
    if people.windows(2).any(|p| p[0].id == p[1].id) {
        return Err(invalid("duplicate person"));
    }
    for p in &people {
        if p.group.is_some_and(|g| !group_ids.contains(&g)) {
            return Err(invalid("unknown math group"));
        }
    }
    let mut all: Vec<_> = c.statements.iter().collect();
    all.sort_by_key(|s| s.id);
    if all.windows(2).any(|s| s[0].id == s[1].id) {
        return Err(invalid("duplicate statement"));
    }
    let dimension = all.first().map_or(0, |s| s.embedding.len());
    // Check vector bytes before normalization, pair matrices or dense cells.
    let embedding_cells = all
        .iter()
        .try_fold(0usize, |n, s| n.checked_add(s.embedding.len()))
        .ok_or_else(|| size("embedding size overflow"))?;
    if embedding_cells > MAX_ATOM_BYTES / 8 {
        return Err(size("embedding byte limit"));
    }
    for s in &all {
        if !s.position.iter().all(|x| x.is_finite()) {
            return Err(invalid("non-finite statement position"));
        }
        if s.embedding.is_empty() {
            return Err(missing("original statement embeddings"));
        }
        if s.embedding.len() != dimension || !s.embedding.iter().all(|x| x.is_finite()) {
            return Err(invalid("embedding shape or non-finite value"));
        }
        let norm = dot(&s.embedding, &s.embedding);
        if !norm.is_finite() || norm <= 1e-20 {
            return Err(invalid("embedding norm"));
        }
        let topics: BTreeSet<_> = s.topics.iter().collect();
        if topics.len() != s.topics.len() {
            return Err(invalid("duplicate topic membership"));
        }
    }
    if embedding_digest(&c.statements) != c.source.embedding_sha256 {
        return Err(invalid("embedding digest mismatch"));
    }
    if c.storage_agree != StorageConvention::CURRENT.agree
        && c.storage_agree != -StorageConvention::CURRENT.agree
    {
        return Err(invalid("storage convention"));
    }
    let convention = StorageConvention {
        agree: c.storage_agree,
    };
    let person_index: BTreeMap<_, _> = people.iter().enumerate().map(|(i, p)| (p.id, i)).collect();
    let statement_ids: BTreeSet<_> = all.iter().map(|s| s.id).collect();
    let mut observed = BTreeSet::new();
    let mut choices = BTreeMap::new();
    for row in &c.votes {
        if !person_index.contains_key(&row.person) || !statement_ids.contains(&row.statement) {
            return Err(invalid("vote outside captured visible rows"));
        }
        let choice = convention
            .decode(Some(row.storage_value))
            .ok_or_else(|| invalid("invalid stored vote"))?;
        if let Some(previous) = choices.insert((row.person, row.statement), choice)
            && previous != choice
        {
            return Err(invalid("ambiguous latest vote tie"));
        }
        observed.insert(row.statement);
    }
    // Analysis includes every captured person, including zero-vote people and
    // ungrouped voters. Columns with no observed cells cannot be predictors.
    let statements: Vec<_> = all
        .into_iter()
        .filter(|s| observed.contains(&s.id))
        .collect();
    if statements.len() > MAX_ELIGIBLE_STATEMENTS {
        return Err(size("eligible statement limit"));
    }
    let cells = people
        .len()
        .checked_mul(statements.len())
        .ok_or_else(|| size("cell count overflow"))?;
    if cells > MAX_CELLS {
        return Err(size("person by statement cell limit"));
    }
    let m = statements.len();
    let n = people.len();
    let mut matrix = Matrix {
        n,
        m,
        x: vec![f64::NAN; cells],
    };
    let index: BTreeMap<_, _> = statements
        .iter()
        .enumerate()
        .map(|(j, s)| (s.id, j))
        .collect();
    for (&(person, statement), &choice) in &choices {
        matrix.x[person_index[&person] * m + index[&statement]] = choice.semantic_value();
    }
    let mut groups = groups;
    groups.sort_by_key(|g| g.id);
    Ok(Prepared {
        statements,
        people,
        groups,
        matrix,
        pairs: choices.len(),
        choices,
    })
}

fn selector(
    c: &Capture,
    statements: &[&Statement],
    geometry: &Geometry,
    columns: &[usize],
    seed: usize,
) -> StatementSet {
    let mut set = StatementSet::new(
        &c.source,
        columns.iter().map(|&j| statements[j].id).collect(),
        "embedding-neighbourhood",
        BTreeMap::from([
            ("cosine_cutoff".into(), geometry.cutoff),
            ("near_copy_cosine".into(), RULE.near_copy_cosine),
            ("maximum_statements".into(), RULE.maximum_set as f64),
        ]),
        None,
    );
    set.seed = Some(statements[seed].id);
    set
}
fn expected(worlds: impl Iterator<Item = Classes>) -> Expected {
    let mut out = Expected::default();
    let mut count = 0;
    for c in worlds {
        out.consistent_for += c.consistent_for as f64;
        out.consistent_against += c.consistent_against as f64;
        out.mixed += c.mixed as f64;
        out.too_few += c.too_few as f64;
        count += 1;
    }
    if count > 0 {
        let n = count as f64;
        out.consistent_for /= n;
        out.consistent_against /= n;
        out.mixed /= n;
        out.too_few /= n;
        let eligible = out.consistent_for + out.consistent_against + out.mixed;
        if eligible > 0.0 {
            out.every_time_share = Some((out.consistent_for + out.consistent_against) / eligible);
        }
    }
    out
}
fn across(counts: &Classes, groups: &[GroupCounts]) -> AcrossGroups {
    let side = if counts.consistent_for >= counts.consistent_against {
        Class::ConsistentFor
    } else {
        Class::ConsistentAgainst
    };
    let shares: Vec<_> = groups
        .iter()
        .filter_map(|g| {
            g.group.map(|id| {
                (
                    id,
                    (g.counts.eligible() > 0).then(|| {
                        if side == Class::ConsistentFor {
                            g.counts.consistent_for as f64 / g.counts.eligible() as f64
                        } else {
                            g.counts.consistent_against as f64 / g.counts.eligible() as f64
                        }
                    }),
                )
            })
        })
        .collect();
    let smallest_to_largest = if shares.is_empty() || shares.iter().any(|s| s.1.is_none()) {
        None
    } else {
        let lo = shares
            .iter()
            .filter_map(|s| s.1)
            .fold(f64::INFINITY, f64::min);
        let hi = shares.iter().filter_map(|s| s.1).fold(0.0, f64::max);
        (hi > 0.0).then(|| lo / hi)
    };
    AcrossGroups {
        larger_side: side,
        shares,
        smallest_to_largest,
        supported: groups.iter().filter(|g| g.group.is_some()).count() >= 2
            && smallest_to_largest.is_some_and(|r| r >= 0.5),
    }
}

/// Compute a document from a coherent, already-captured input. Refusals apply
/// only to this offline analysis; this function never handles vote submission.
/// Empty sets are successful, with measured-zero and insufficient-evidence
/// states distinguished. All configured repeats are mandatory.
pub fn compute(c: &Capture) -> Result<Document, Refusal> {
    compute_inner(c, None)
}

/// Analyze a reusable selector result with the same gates as automatic
/// neighbourhood selection. Topic membership does not waive cosine, near-copy,
/// support or validation requirements. Wider selectors are refused, not cut.
pub fn compute_selected(c: &Capture, selected: &StatementSet) -> Result<Document, Refusal> {
    if selected.ids.len() > RULE.maximum_set {
        return Err(size("selected statement set limit"));
    }
    let canonical = StatementSet::new(
        &c.source,
        selected.ids.clone(),
        &selected.selector,
        selected.parameters.clone(),
        selected.topic.clone(),
    );
    if selected.schema != canonical.schema
        || selected.version != 1
        || selected.ids != canonical.ids
        || selected.sha256 != canonical.sha256
        || selected.source_run != c.source.run
        || selected.source_selection != c.source.selection
        || selected.parameters.values().any(|x| !x.is_finite())
    {
        return Err(invalid("statement selector binding"));
    }
    let expected = match (selected.selector.as_str(), &selected.topic, selected.seed) {
        ("stored-topic", Some(topic), None) => topic_selector(c, topic.clone()),
        ("embedding-neighbourhood", None, Some(seed)) => neighbourhood_selector(c, seed)?,
        _ => return Err(invalid("unknown statement selector")),
    };
    if *selected != expected {
        return Err(invalid(
            "statement selector is not the captured vote-independent selection",
        ));
    }
    if selected
        .ids
        .iter()
        .any(|id| !c.statements.iter().any(|s| s.id == *id))
    {
        return Err(invalid("selector outside visible statements"));
    }
    compute_inner(c, Some(selected))
}

fn compute_inner(c: &Capture, selected: Option<&StatementSet>) -> Result<Document, Refusal> {
    let p = prepare(c)?;
    if !fits(&c.source, MAX_DOCUMENT_BYTES) {
        return Err(size("document byte limit"));
    }
    let v = &p.matrix;
    let allowed: Option<BTreeSet<usize>> = selected.map(|set| {
        p.statements
            .iter()
            .enumerate()
            .filter(|(_, s)| set.ids.binary_search(&s.id).is_ok())
            .map(|(j, _)| j)
            .collect()
    });
    let mut memberships: BTreeMap<TopicMembership, Vec<i64>> = BTreeMap::new();
    for s in &c.statements {
        for topic in &s.topics {
            memberships.entry(topic.clone()).or_default().push(s.id);
        }
    }
    // Lower bounds on serialized output, before duplicating source strings or
    // allocating statement-by-group counts. The exact byte limit still follows.
    if memberships.len().saturating_mul(
        c.source
            .run
            .len()
            .saturating_add(c.source.selection.len())
            .saturating_add(64),
    ) > MAX_DOCUMENT_BYTES
        || c.statements
            .len()
            .saturating_mul(p.groups.len().saturating_add(2))
            .saturating_mul(32)
            > MAX_DOCUMENT_BYTES
    {
        return Err(size("document byte limit"));
    }
    let topic_sets = memberships
        .into_iter()
        .map(|(topic, ids)| {
            StatementSet::new(&c.source, ids, "stored-topic", BTreeMap::new(), Some(topic))
        })
        .collect();
    let group_order: Vec<_> = p
        .groups
        .iter()
        .map(|g| Some(g.id))
        .chain(std::iter::once(None))
        .collect();
    let group_index: BTreeMap<_, _> = group_order
        .iter()
        .enumerate()
        .map(|(i, &g)| (g, i))
        .collect();
    let mut group_rows = vec![Vec::new(); group_order.len()];
    let mut person_group = BTreeMap::new();
    for (i, person) in p.people.iter().enumerate() {
        let group = group_index[&person.group];
        group_rows[group].push(i);
        person_group.insert(person.id, group);
    }
    let mut all: Vec<_> = c.statements.iter().collect();
    all.sort_by_key(|s| s.id);
    let mut statements: Vec<_> = all
        .into_iter()
        .map(|s| {
            let counts = VoteCounts {
                missing: p.people.len(),
                ..VoteCounts::default()
            };
            let groups: Vec<_> = group_order
                .iter()
                .enumerate()
                .map(|(i, &g)| {
                    (
                        g,
                        VoteCounts {
                            missing: group_rows[i].len(),
                            ..VoteCounts::default()
                        },
                    )
                })
                .collect();
            let mut topics = s.topics.clone();
            topics.sort();
            StatementView {
                id: s.id,
                text: s.text.clone(),
                position: s.position,
                topics,
                counts,
                groups,
            }
        })
        .collect();
    let statement_index: BTreeMap<_, _> = statements
        .iter()
        .enumerate()
        .map(|(j, s)| (s.id, j))
        .collect();
    for (&(person, statement), &choice) in &p.choices {
        let s = &mut statements[statement_index[&statement]];
        s.counts.missing -= 1;
        s.counts.add(Some(choice));
        let g = &mut s.groups[person_group[&person]].1;
        g.missing -= 1;
        g.add(Some(choice));
    }
    let grouped = p.people.iter().filter(|p| p.group.is_some()).count();
    let mut document = Document {
        schema: SCHEMA,
        code_sha256: code_digest(),
        rule: RULE,
        source: c.source.clone(),
        counts: Counts {
            conversation_people: c.conversation_people,
            captured_people: p.people.len(),
            analysis_people: v.n,
            grouped_people: grouped,
            ungrouped_people: v.n - grouped,
            latest_pairs: p.pairs,
            submitted_statements: c.submitted_statements,
            visible_statements: c.statements.len(),
            analysis_statements: v.m,
            geometric_seeds: 0,
            completely_validated_seeds: 0,
            drawn_people: 0,
        },
        evidence: Evidence::InsufficientEvidence,
        reason: "insufficient observations for the fixed validation recipe".into(),
        method: "Vote-dependent selection, PCA and regression are fitted inside each training split. Three repeated five-fold fits choose the component grid within each training half; eight half-splits and thirty mask- and total-preserving null worlds per split validate pair agreement. All repeats must be usable. Full-data refits are descriptive only. Results can differ from earlier exploratory calculations.",
        cosine_cutoff: None,
        groups: p.groups.clone(),
        statements,
        topic_sets,
        sets: Vec::new(),
        introductory_statements: [None, None],
        geometry: "snapshot cold mean-imputed PCA; fixed power iteration; captured math labels unchanged; null positions mean degenerate axes",
        drawing_statements: Vec::new(),
        drawing: Vec::new(),
    };
    let mut kept_cores = Vec::new();
    if v.m > RULE.minimum_neighbours && v.n >= RULE.minimum_display_people {
        let geometry = Geometry::new(&p.statements);
        document.cosine_cutoff = Some(geometry.cutoff);
        document.counts.geometric_seeds = (0..v.m)
            .filter(|&j| {
                geometry
                    .candidate(j, &vec![true; v.m], allowed.as_ref())
                    .len()
                    > RULE.minimum_neighbours
            })
            .count();
        let (validated, complete, insufficient) =
            analysis::validate(v, &geometry, &p.statements, allowed.as_ref());
        document.counts.completely_validated_seeds = complete;
        let split = analysis::split_statements(v);
        if !insufficient {
            document.evidence = Evidence::MeasuredZero;
            document.reason = "no statement set passed the fixed gates".into();
        }
        // Only after held-out validation: descriptive full-data core and counts.
        let fit = TwoDimensional::fit(v);
        let residual = fit.residuals(v);
        let mut candidates = Vec::new();
        for validated in validated {
            let neighbours = geometry.candidate(validated.seed, &split, allowed.as_ref());
            let mut core = Core::fit(&residual, &neighbours);
            let heading = core.orient_heading(&geometry);
            let counts = core.counts(v, 0..v.n);
            if core.columns.len() < RULE.minimum_core
                || core.minimum < RULE.minimum_signed_correlation
                || counts.eligible() < RULE.minimum_display_people
            {
                continue;
            }
            candidates.push((validated, neighbours, core, heading, counts));
        }
        candidates.sort_by(|a, b| {
            b.0.excess
                .total_cmp(&a.0.excess)
                .then(a.2.columns.cmp(&b.2.columns))
                .then(a.0.seed.cmp(&b.0.seed))
        });
        let mut used: BTreeSet<usize> = BTreeSet::new();
        for (validated, neighbours, core, heading, counts) in candidates {
            if core.columns.iter().any(|j| used.contains(j)) {
                continue;
            }
            if document.sets.len().saturating_add(1).saturating_mul(
                c.source
                    .run
                    .len()
                    .saturating_add(c.source.selection.len())
                    .saturating_add(64),
            ) > MAX_DOCUMENT_BYTES
            {
                return Err(size("document byte limit"));
            }
            used.extend(core.columns.iter().copied());
            let group_counts: Vec<_> = group_rows
                .iter()
                .map(|rows| core.counts(v, rows.iter().copied()))
                .collect();
            let groups: Vec<_> = group_order
                .iter()
                .enumerate()
                .map(|(i, &group)| GroupCounts {
                    group,
                    people: group_rows[i].len(),
                    counts: group_counts[i].clone(),
                    expected: Expected::default(),
                })
                .collect();
            let across_groups = across(&counts, &groups);
            document.sets.push(Bloc {
                selector: selected.cloned().unwrap_or_else(|| {
                    selector(c, &p.statements, &geometry, &neighbours, validated.seed)
                }),
                core: core.columns.iter().map(|&j| p.statements[j].id).collect(),
                excluded_neighbours: selected
                    .map_or_else(
                        || {
                            neighbours
                                .iter()
                                .map(|&j| p.statements[j].id)
                                .collect::<Vec<_>>()
                        },
                        |s| s.ids.clone(),
                    )
                    .into_iter()
                    .filter(|id| !core.columns.iter().any(|&j| p.statements[j].id == *id))
                    .collect(),
                orientations: core.orientations.clone(),
                heading_statement: p.statements[heading].id,
                heading: p.statements[heading].text.clone(),
                held_out_pair_agreement: validated
                    .validation
                    .iter()
                    .map(|v| v.pair_agreement)
                    .sum::<f64>()
                    / RULE.half_splits as f64,
                null_pair_agreement: validated
                    .validation
                    .iter()
                    .map(|v| v.null_pair_agreement)
                    .sum::<f64>()
                    / RULE.half_splits as f64,
                held_out_excess: validated.excess,
                minimum_signed_correlation: core.minimum,
                validation: validated.validation,
                counts,
                expected: Expected::default(),
                groups,
                across_groups,
            });
            kept_cores.push(core);
        }
        if !kept_cores.is_empty() {
            let fitted = fit.fitted(v);
            // Stream one world at a time: never retain thirty dense matrices.
            let mut totals = vec![Vec::new(); kept_cores.len()];
            let mut by_group = vec![vec![Vec::new(); group_order.len()]; kept_cores.len()];
            for w in 0..RULE.null_worlds {
                let world = null_world(v, &fitted, RULE.descriptive_null_seed + w as u64);
                for (i, core) in kept_cores.iter().enumerate() {
                    totals[i].push(core.counts(&world, 0..v.n));
                    for (g, rows) in group_rows.iter().enumerate() {
                        by_group[i][g].push(core.counts(&world, rows.iter().copied()));
                    }
                }
            }
            for (i, bloc) in document.sets.iter_mut().enumerate() {
                bloc.expected = expected(totals[i].iter().cloned());
                for (g, counts) in bloc.groups.iter_mut().enumerate() {
                    counts.expected = expected(by_group[i][g].iter().cloned());
                }
            }
            document.evidence = Evidence::PassingSets;
            document.reason = "statement sets passed all fixed gates".into();
            document.introductory_statements[1] =
                document.sets.first().map(|b| b.heading_statement);
        }
        // Introductory 2D example: maximum variance explained on full data,
        // labelled descriptive, never used in selection or validation.
        document.introductory_statements[0] = (0..v.m)
            .filter(|&j| split[j])
            .max_by(|&a, &b| {
                let explained = |j| {
                    let total = numerics::stats(v, j).2;
                    let remainder = numerics::stats(&residual, j).2;
                    total - remainder
                };
                explained(a)
                    .total_cmp(&explained(b))
                    .then(a.cmp(&b).reverse())
            })
            .map(|j| p.statements[j].id);
    }
    draw(&mut document, &p, &kept_cores);
    if !fits(&document, MAX_DOCUMENT_BYTES) {
        return Err(size("document byte limit"));
    }
    Ok(document)
}

fn choice(x: f64) -> Option<VoteChoice> {
    [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass]
        .into_iter()
        .find(|c| c.semantic_value() == x)
}
fn draw(document: &mut Document, p: &Prepared<'_>, cores: &[Core]) {
    let v = &p.matrix;
    if v.m == 0 || v.n == 0 {
        return;
    }
    let ids: BTreeSet<_> = document
        .sets
        .iter()
        .flat_map(|b| b.core.iter().copied())
        .chain(document.introductory_statements.into_iter().flatten())
        .collect();
    document.drawing_statements = ids.iter().copied().collect();
    let columns: Vec<_> = p
        .statements
        .iter()
        .enumerate()
        .filter(|(_, s)| ids.contains(&s.id))
        .map(|(j, _)| j)
        .collect();
    let pca = Pca::fit(v, 2);
    let scores = pca.scores(v, &[]);
    let drawable = pca.axes.iter().all(|axis| dot(axis, axis) > 0.5);
    let mut sample: Vec<_> = (0..v.n).collect();
    let salt = u64::from_str_radix(&document.source.input_sha256[..16], 16).unwrap_or(0);
    Random(RULE.drawing_seed ^ salt).shuffle(&mut sample);
    sample.truncate(MAX_DRAW);
    // Keep shuffled, document-local order: no participant ID or stable person
    // key escapes, and every statement column uses precisely the same order.
    document.drawing = sample
        .into_iter()
        .enumerate()
        .map(|(index, i)| DrawingPerson {
            index,
            group: p.people[i].group,
            position: drawable.then(|| [scores[i][0], scores[i][1]]),
            votes: columns.iter().map(|&j| choice(v.at(i, j))).collect(),
            classes: cores.iter().map(|core| core.class(v, i)).collect(),
        })
        .collect();
    document.counts.drawn_people = document.drawing.len();
}
