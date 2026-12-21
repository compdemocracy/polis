//! Decide which stored jobs and results a pass may remove. All rows belong to
//! one listed conversation and queue environment, read after taking its lock.
//! A protection error cancels the entire pass, including the input sweep.
//! No input is a removal candidate here. The separate sweep marks inputs from
//! every remaining admission (including other programs) and stored result.

use super::due::chain_key;
use super::store::{ADMISSION_SCHEMA, AdmissionFrame, ChainKey, ChainState};
use super::{MathKind, admission, steps};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::time::SystemTime;
use uuid::Uuid;

pub mod exec;

#[cfg(test)]
mod tests;

/// The caller selects one listed conversation. Math attributes downstream
/// keys by deriving them from roots under its label. Routing supplies the
/// keys derived from its label and rules.
pub enum Program {
    Math { zid: i32, label: String },
    Routing { keys: BTreeSet<ChainKey> },
}

pub struct Chain {
    pub key: ChainKey,
    pub kind: MathKind,
    pub state: ChainState,
    pub created: SystemTime,
    pub root_order: i64,
    /// The tail, its admission and the newest stored result, all from the
    /// same tail read. A later success cannot change any of these fields.
    pub tail: Tail,
}

pub struct Tail {
    pub job: Uuid,
    pub previous: Option<Uuid>,
    pub source: String,
    pub state: Option<String>,
    pub newest: Option<Uuid>,
    pub unexpected_successor: Option<Uuid>,
}

pub struct StoredResult {
    pub root: Uuid,
    pub order: i64,
    pub output_digest: String,
    pub input_digest: Option<String>,
}

/// A dependency projected from a successfully decoded manifest or run record.
#[derive(Clone)]
pub struct BoundResult {
    pub job: Uuid,
    pub output_digest: String,
}

pub struct Manifest {
    pub capture: String,
    pub seed: Option<String>,
    pub previous: Option<BoundResult>,
    pub upstream: Option<BoundResult>,
    pub pca_start: Option<BoundResult>,
}

impl BoundResult {
    fn from_ref(id: &str, output_digest: String, read: Read) -> Result<Self, NoPlan> {
        let job = Uuid::parse_str(id).map_err(|_| NoPlan(read, Failure::Unreadable))?;
        Ok(Self { job, output_digest })
    }
}

impl Manifest {
    /// Decode the stored bytes before reading the result IDs they name.
    /// Routing supplies the same fields from its own manifest format.
    pub fn math(bytes: &[u8]) -> Result<Self, NoPlan> {
        let m = admission::Manifest::parse(bytes)
            .map_err(|_| NoPlan(Read::Manifests, Failure::Unreadable))?;
        let binding = |r: admission::JobRef| {
            BoundResult::from_ref(&r.job_id, r.output_sha256, Read::Manifests)
        };
        Ok(Self {
            capture: m.capture.sha256,
            seed: m.seed.map(|s| s.sha256),
            previous: m.previous.map(binding).transpose()?,
            upstream: m.upstream.map(binding).transpose()?,
            pca_start: m.pca_start.map(binding).transpose()?,
        })
    }
}

pub struct RunRecord {
    pub folded_in: Option<BoundResult>,
}

impl RunRecord {
    pub fn math(bytes: &[u8]) -> Result<Self, NoPlan> {
        let record =
            steps::RunRecord::parse(bytes).ok_or(NoPlan(Read::RunRecords, Failure::Unreadable))?;
        let folded_in = record
            .folded_in
            .map(|r| BoundResult::from_ref(&r.job_id, r.output_sha256, Read::RunRecords))
            .transpose()?;
        Ok(Self { folded_in })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    Chains,
    Tails,
    QueueStates,
    Frames,
    Manifests,
    Results,
    RunRecords,
    Inputs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Missing,
    Unreadable,
    UnexpectedSuccessor,
    Failed,
    TimeLimit,
    RowLimit,
    Unexamined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoPlan(pub Read, pub Failure);

/// Complete protection reads, not a page of deletion candidates. Supply all
/// chains of this program's kinds, their tail reads, every matching frame,
/// the decoded manifests and run records those reads require, and existence
/// of the capture and seed digests they name. Results are the union of the
/// newest N per root, bound rows and complete downstream skip-count ranges.
/// A reader owns proving every protection range was read completely and must
/// return Err for any partial range or failed decode; candidate pages can
/// only disprove completeness, never prove it. It must exclude tail IDs seen
/// unfinished from later result reads before LIMIT.
pub struct Rows {
    pub chains: BTreeMap<Uuid, Chain>,
    pub results: BTreeMap<Uuid, StoredResult>,
    pub frames: Vec<AdmissionFrame>,
    pub manifests: BTreeMap<String, Manifest>,
    pub records: BTreeMap<String, RunRecord>,
    pub inputs: BTreeSet<String>,
    pub refused: BTreeSet<Uuid>,
}

/// One distinct admission from the indicated root and its later queue read.
#[derive(Clone)]
pub struct Candidate {
    pub job: Uuid,
    pub previous: Option<Uuid>,
    pub order: i64,
    pub state: String,
    pub has_result: bool,
}

/// Per-root, bounded candidate reads. Omit a page if its read failed.
/// `oldest` comes from that root's results with protected/refused IDs
/// excluded before LIMIT. For ended chains, `from_tail` follows the tail
/// admission's previous links, including terminal jobs without results.
#[derive(Clone, Default)]
pub struct Candidates {
    pub oldest: Vec<Candidate>,
    pub from_tail: Vec<Candidate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    ResultOnly(Uuid),
    WholeJob(Uuid),
}

fn finished(state: &str) -> bool {
    matches!(state, "succeeded" | "dead" | "cancelled")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewestBound {
    /// Fewer than the required newest results were supplied, so every
    /// non-unfinished stored result of this root must already be in
    /// `rows.results`.
    All,
    /// At least the required newest results were supplied; this is the
    /// `(Reverse(order), job)` key of the boundary result.
    Through(Reverse<i64>, Uuid),
}

pub struct Protection<'a> {
    rows: &'a Rows,
    /// Attributable roots and their upstream root, including ended chains.
    parents: BTreeMap<Uuid, Option<Uuid>>,
    jobs: BTreeSet<Uuid>,
    results: BTreeSet<Uuid>,
    unfinished: BTreeSet<Uuid>,
    /// Per-root boundary of the newest-results protection read (newest `keep`
    /// for active roots, newest 1 for ended roots).
    newest_bound: BTreeMap<Uuid, NewestBound>,
    /// Lowest active downstream floor on each active upstream root: every
    /// non-unfinished stored result with `order > floor` must be in
    /// `rows.results`.
    downstream_floor: BTreeMap<Uuid, i64>,
}

fn lineage(program: &Program, rows: &Rows) -> BTreeMap<Uuid, Option<Uuid>> {
    let mut parents = BTreeMap::new();
    match program {
        Program::Routing { keys } => {
            for (&root, c) in &rows.chains {
                if c.kind == MathKind::RoutingWeights && keys.contains(&c.key) {
                    parents.insert(root, None);
                }
            }
        }
        Program::Math { zid, label } => {
            let mut keys = BTreeMap::from([(chain_key(*zid, label, MathKind::Pca, None), None)]);
            for (kind, next) in [
                (MathKind::Pca, Some(MathKind::Kmeans)),
                (MathKind::Kmeans, Some(MathKind::Repness)),
                (MathKind::Repness, None),
            ] {
                let mut downstream = BTreeMap::new();
                for (&root, c) in &rows.chains {
                    if c.kind == kind
                        && let Some(parent) = keys.get(&c.key)
                    {
                        parents.insert(root, *parent);
                        if let Some(next) = next {
                            downstream.insert(chain_key(*zid, label, next, Some(root)), Some(root));
                        }
                    }
                }
                keys = downstream;
            }
        }
    }
    parents
}

fn lineage_path(parents: &BTreeMap<Uuid, Option<Uuid>>, mut root: Uuid) -> Vec<Uuid> {
    let mut path = vec![root];
    while let Some(up) = parents.get(&root).copied().flatten() {
        path.push(up);
        root = up;
    }
    path.reverse();
    path
}

/// Same-key replacement order between two distinct roots of one `chain_key`.
/// Never compares ticks (which reset) or random UUIDs. Returns `false` when
/// recency cannot be established unambiguously from the supplied rows.
fn same_key_newer(rows: &Rows, newer: Uuid, older: Uuid) -> bool {
    if newer == older {
        return false;
    }
    let a = &rows.chains[&older];
    let b = &rows.chains[&newer];
    match (b.state == ChainState::Active, a.state == ChainState::Active) {
        (true, false) => b.created >= a.created,
        (false, true) | (true, true) => false,
        (false, false) => b.created > a.created,
    }
}

/// Whether attributable root `newer` is provably a newer replacement lineage
/// than `older` of the same math kind. Returns `false` when recency is
/// ambiguous or contradictory, so both candidates stay protected.
fn lineage_newer(
    rows: &Rows,
    parents: &BTreeMap<Uuid, Option<Uuid>>,
    newer: Uuid,
    older: Uuid,
) -> bool {
    if newer == older {
        return false;
    }
    let old_path = lineage_path(parents, older);
    let new_path = lineage_path(parents, newer);
    if old_path.len() != new_path.len() {
        return false;
    }
    let Some((&new_div, &old_div)) = new_path.iter().zip(&old_path).find(|(n, o)| n != o) else {
        return false;
    };
    same_key_newer(rows, new_div, old_div)
        && rows.chains[&newer].created >= rows.chains[&older].created
}

impl<'a> Protection<'a> {
    fn keep_result(&mut self, job: Uuid) -> Result<&'a StoredResult, NoPlan> {
        let r = self
            .rows
            .results
            .get(&job)
            .ok_or(NoPlan(Read::Results, Failure::Missing))?;
        if self.unfinished.contains(&job) || !self.rows.chains.contains_key(&r.root) {
            return Err(NoPlan(Read::Results, Failure::Unreadable));
        }
        self.jobs.extend([job, r.root]);
        self.results.insert(job);
        Ok(r)
    }

    fn bound(&mut self, binding: &BoundResult) -> Result<&'a StoredResult, NoPlan> {
        let r = self.keep_result(binding.job)?;
        if r.output_digest != binding.output_digest {
            return Err(NoPlan(Read::Results, Failure::Unreadable));
        }
        Ok(r)
    }

    fn record(&self, r: &StoredResult) -> Result<&'a RunRecord, NoPlan> {
        r.input_digest
            .as_ref()
            .and_then(|d| self.rows.records.get(d))
            .ok_or(NoPlan(Read::RunRecords, Failure::Missing))
    }

    fn folded_in(&mut self, r: &StoredResult) -> Result<(), NoPlan> {
        let pca = self
            .record(r)?
            .folded_in
            .as_ref()
            .ok_or(NoPlan(Read::RunRecords, Failure::Missing))?;
        self.bound(pca)?;
        Ok(())
    }

    fn unfinished_reads(&mut self, c: &Chain, frames: &[&AdmissionFrame]) -> Result<(), NoPlan> {
        let tail = &c.tail;
        let mut matches_admission = false;
        for f in frames {
            if f.schema != ADMISSION_SCHEMA || f.kind != c.kind.name() {
                return Err(NoPlan(Read::Frames, Failure::Unreadable));
            }
            let previous = f
                .previous_job_id
                .as_deref()
                .map(Uuid::parse_str)
                .transpose()
                .map_err(|_| NoPlan(Read::Frames, Failure::Unreadable))?;
            matches_admission |= previous == tail.previous;
            let m = self
                .rows
                .manifests
                .get(&f.manifest_sha256)
                .ok_or(NoPlan(Read::Manifests, Failure::Missing))?;
            if m.previous.as_ref().map(|p| p.job) != previous
                || (c.kind != MathKind::RoutingWeights && m.seed.is_some() == previous.is_some())
            {
                return Err(NoPlan(Read::Manifests, Failure::Unreadable));
            }
            if !self.rows.inputs.contains(&m.capture)
                || m.seed
                    .as_ref()
                    .is_some_and(|s| !self.rows.inputs.contains(s))
            {
                return Err(NoPlan(Read::Inputs, Failure::Missing));
            }
            for binding in [&m.previous, &m.pca_start].into_iter().flatten() {
                self.bound(binding)?;
            }
            match (&m.upstream, c.kind) {
                (Some(u), MathKind::Repness) => {
                    let r = self.bound(u)?;
                    self.folded_in(r)?;
                }
                (Some(u), MathKind::Kmeans) => {
                    let r = self.bound(u)?;
                    self.record(r)?;
                }
                (None, MathKind::Pca | MathKind::RoutingWeights) => {}
                _ => return Err(NoPlan(Read::Manifests, Failure::Unreadable)),
            }
        }
        if !matches_admission {
            return Err(NoPlan(Read::Frames, Failure::Missing));
        }
        Ok(())
    }

    /// The exclusion set for the oldest-result query, including refusals
    /// and IDs kept before a result exists.
    pub fn excluded_results(&self) -> &BTreeSet<Uuid> {
        &self.results
    }
}

/// Compute protection first so a reader can exclude it before paging candidates.
pub fn protect<'a>(
    program: &Program,
    keep: NonZeroUsize,
    read: Result<&'a Rows, NoPlan>,
) -> Result<Protection<'a>, NoPlan> {
    let rows = read?;
    let mut p = Protection {
        rows,
        parents: lineage(program, rows),
        jobs: rows.refused.clone(),
        results: rows.refused.clone(),
        unfinished: BTreeSet::new(),
        newest_bound: BTreeMap::new(),
        downstream_floor: BTreeMap::new(),
    };
    for (&root, c) in &rows.chains {
        let t = &c.tail;
        let state = t
            .state
            .as_ref()
            .ok_or(NoPlan(Read::QueueStates, Failure::Missing))?;
        if t.unexpected_successor.is_some() {
            return Err(NoPlan(Read::Tails, Failure::UnexpectedSuccessor));
        }
        if t.newest
            .is_some_and(|id| rows.results.get(&id).is_none_or(|r| r.root != root))
        {
            return Err(NoPlan(Read::Results, Failure::Missing));
        }
        if state == "succeeded"
            && t.newest != Some(t.job)
            && (c.state == ChainState::Active || t.job != root || t.newest.is_some())
        {
            return Err(NoPlan(Read::Results, Failure::Missing));
        }
        if !finished(state) {
            if !matches!(
                state.as_str(),
                "queued" | "running" | "retry_wait" | "parked"
            ) {
                return Err(NoPlan(Read::QueueStates, Failure::Unreadable));
            }
            p.unfinished.insert(t.job);
            p.jobs.extend([root, t.job]);
            p.jobs.extend(t.previous);
            p.results.insert(t.job);
        }
    }
    let mut by_root = BTreeMap::<Uuid, Vec<(Reverse<i64>, Uuid)>>::new();
    for (&id, r) in &rows.results {
        if !p.unfinished.contains(&id) {
            by_root
                .entry(r.root)
                .or_default()
                .push((Reverse(r.order), id));
        }
    }
    for group in by_root.values_mut() {
        group.sort_unstable();
    }
    let mut frames = BTreeMap::<_, Vec<_>>::new();
    for f in &rows.frames {
        frames
            .entry((f.chain_key.as_str(), f.source_id.as_str()))
            .or_default()
            .push(f);
    }
    for c in rows.chains.values() {
        if p.unfinished.contains(&c.tail.job) {
            let key = (c.key.as_str(), c.tail.source.as_str());
            p.unfinished_reads(c, frames.get(&key).map(Vec::as_slice).unwrap_or_default())?;
        }
    }

    let mut due = BTreeMap::new();
    let mut served = BTreeMap::new();
    let mut fallback = BTreeMap::new();
    for (&root, c) in &rows.chains {
        let Some(parent) = p.parents.get(&root).copied() else {
            continue;
        };
        let active = c.state == ChainState::Active;
        let results = by_root.get(&root).map(Vec::as_slice).unwrap_or_default();
        if results.first().map(|&(_, id)| id) != c.tail.newest {
            return Err(NoPlan(Read::Results, Failure::Unreadable));
        }
        let required = if active { keep.get() } else { 1 };
        let bound = match results.get(required - 1) {
            Some(&(order, id)) => NewestBound::Through(order, id),
            None => NewestBound::All,
        };
        p.newest_bound.insert(root, bound);
        if active {
            p.jobs.extend([root, c.tail.job]);
            for &(_, id) in results.iter().take(keep.get()) {
                p.keep_result(id)?;
            }
            if c.kind == MathKind::Kmeans
                && let Some(id) = c.tail.newest
            {
                p.folded_in(&rows.results[&id])?;
            }
            if let Some(up) = parent
                && rows.chains[&up].state == ChainState::Active
            {
                let floor = c
                    .tail
                    .newest
                    .map_or(c.root_order, |id| rows.results[&id].order);
                p.downstream_floor
                    .entry(up)
                    .and_modify(|f| *f = (*f).min(floor))
                    .or_insert(floor);
                for &(Reverse(order), id) in by_root.get(&up).into_iter().flatten() {
                    if order <= floor {
                        break;
                    }
                    p.keep_result(id)?;
                }
            }
        }
        if parent.is_none_or(|id| rows.chains[&id].state == ChainState::Active) {
            let newest = due.entry(&c.key).or_insert((c.created, root));
            *newest = (*newest).max((c.created, root));
        }
        if c.kind == MathKind::RoutingWeights
            && let Some(&(tick, job)) = results.first()
        {
            let rank = (!active, tick, job);
            let winner = served.entry(&c.key).or_insert(rank);
            *winner = (*winner).min(rank);
            // Supersession can end the active chain after the chain read.
            let winner = fallback.entry(&c.key).or_insert((tick, job));
            *winner = (*winner).min((tick, job));
        }
    }
    for (_, root) in due.into_values() {
        let t = &rows.chains[&root].tail;
        p.jobs.extend([root, t.job]);
        if let Some(id) = t.newest {
            p.keep_result(id)?;
        }
    }
    // Keep the last successful result separately for each math kind across
    // all attributable roots (active and ended), with its job, root, and
    // ancestor roots, until a newer replacement lineage actually commits a
    // successful result. Ambiguous recency retains every possible winner.
    if matches!(program, Program::Math { .. }) {
        let mut succeeded_by_kind = BTreeMap::<MathKind, Vec<Uuid>>::new();
        for &root in p.parents.keys() {
            let c = &rows.chains[&root];
            if c.tail.newest.is_some() {
                succeeded_by_kind.entry(c.kind).or_default().push(root);
            }
        }
        for roots in succeeded_by_kind.values() {
            for &root in roots {
                let beaten = roots
                    .iter()
                    .any(|&other| lineage_newer(rows, &p.parents, other, root));
                if !beaten {
                    if let Some(id) = rows.chains[&root].tail.newest {
                        p.keep_result(id)?;
                    }
                    let mut cur = root;
                    while let Some(up) = p.parents.get(&cur).copied().flatten() {
                        p.jobs.insert(up);
                        cur = up;
                    }
                }
            }
        }
    }
    for id in served
        .into_values()
        .map(|(_, _, id)| id)
        .chain(fallback.into_values().map(|(_, id)| id))
    {
        p.keep_result(id)?;
    }
    Ok(p)
}

impl Protection<'_> {
    /// Reject a candidate page that disproves completeness of `rows.results`
    /// for this root's newest-results boundary or any active downstream floor.
    /// A candidate page is evidence against completeness, never proof of it.
    fn check_page(&self, root: Uuid, page: &Candidates) -> Result<(), NoPlan> {
        let newest = self.newest_bound.get(&root).copied();
        let floor = self.downstream_floor.get(&root).copied();
        for row in page.oldest.iter().chain(&page.from_tail) {
            if !row.has_result || self.unfinished.contains(&row.job) {
                continue;
            }
            let in_newest = match newest {
                Some(NewestBound::All) => true,
                Some(NewestBound::Through(cutoff_order, cutoff_job)) => {
                    (Reverse(row.order), row.job) <= (cutoff_order, cutoff_job)
                }
                None => false,
            };
            let above_floor = floor.is_some_and(|f| row.order > f);
            if (in_newest || above_floor)
                && !self
                    .rows
                    .results
                    .get(&row.job)
                    .is_some_and(|r| r.root == root && r.order == row.order)
            {
                return Err(NoPlan(Read::Results, Failure::Unexamined));
            }
        }
        Ok(())
    }

    /// Pages must be grouped by their actual admission root. A missing or
    /// timed-out page cannot contribute a removal. Any candidate on `oldest`
    /// or `from_tail` that contradicts a carried newest-N boundary or active
    /// downstream floor rejects the entire pass with
    /// `Err(NoPlan(Read::Results, Failure::Unexamined))` before returning any
    /// deletion (and cancels the input sweep as well). A candidate page is
    /// evidence against completeness, never proof of it: the reader still owns
    /// proving every protection range was read.
    ///
    /// Apply only a prefix of the plan. Whole-job removals are ordered
    /// downstream-first and upstream-root-last in one flat list, so an
    /// executor must stop whole-job removals for the pass at the first refusal
    /// (or skip that chain and every dependent upstream root removal) rather
    /// than leave a refused downstream chain under a removed upstream root.
    pub fn removals(&self, pages: &BTreeMap<Uuid, Candidates>) -> Result<Vec<Removal>, NoPlan> {
        // Above the last kept job of an ended chain, only the contiguous
        // tail walk can authorize deletion, even across a short page.
        let mut last_kept = BTreeMap::<Uuid, i64>::new();
        for job in &self.results {
            if let Some(r) = self.rows.results.get(job) {
                let order = last_kept.entry(r.root).or_insert(r.order);
                *order = (*order).max(r.order);
            }
        }
        let mut roots: Vec<_> = self.parents.keys().copied().collect();
        roots.sort_unstable_by_key(|id| {
            let depth = match self.rows.chains[id].kind {
                MathKind::Repness => 2,
                MathKind::Kmeans => 1,
                MathKind::Pca | MathKind::RoutingWeights | MathKind::VoteFactors => 0,
            };
            (Reverse(depth), *id)
        });
        let mut with_children: BTreeSet<_> = BTreeSet::new();
        let mut out = Vec::new();
        for root in roots {
            let chain = &self.rows.chains[&root];
            let mut root_removed = false;
            if let Some(page) = pages.get(&root) {
                self.check_page(root, page)?;
                root_removed = self.chain_removals(
                    root,
                    chain,
                    page,
                    with_children.contains(&root),
                    last_kept.get(&root).copied(),
                    &mut out,
                );
            }
            if !root_removed && let Some(parent) = self.parents[&root] {
                with_children.insert(parent);
            }
        }
        Ok(out)
    }

    fn chain_removals(
        &self,
        root: Uuid,
        c: &Chain,
        page: &Candidates,
        child_stays: bool,
        last_kept: Option<i64>,
        out: &mut Vec<Removal>,
    ) -> bool {
        let unfinished = self.unfinished.contains(&c.tail.job);
        let mut suffix = BTreeSet::new();
        let mut tail_first = Vec::new();
        let root_stays = self.jobs.contains(&root) || child_stays;
        if c.state != ChainState::Active && !unfinished {
            let mut next = Some(c.tail.job);
            for row in &page.from_tail {
                if next != Some(row.job)
                    || !finished(&row.state)
                    || self.jobs.contains(&row.job)
                    || (row.job == root && child_stays)
                    || !suffix.insert(row.job)
                {
                    break;
                }
                tail_first.push(Removal::WholeJob(row.job));
                next = row.previous;
                if row.job == root {
                    break;
                }
            }
        }

        // A wholly removable chain is walked from its tail, even if only a
        // short prefix of that walk fits in this pass.
        if root_stays || unfinished {
            let mut middle: Vec<_> = page.oldest.iter().collect();
            middle.sort_unstable_by_key(|r| (r.order, r.job));
            for row in middle {
                if !row.has_result
                    || !finished(&row.state)
                    || self.results.contains(&row.job)
                    || suffix.contains(&row.job)
                {
                    continue;
                }
                if self.jobs.contains(&row.job) || row.job == root {
                    out.push(Removal::ResultOnly(row.job));
                } else if !unfinished
                    && (self.jobs.contains(&c.tail.job)
                        || row.order <= last_kept.unwrap_or(c.root_order))
                {
                    out.push(Removal::WholeJob(row.job));
                }
            }
        }
        out.extend(tail_first);
        suffix.contains(&root)
    }
}

/// Plan from rows already read. A bounded reader can equivalently call
/// `protect`, read its candidate pages using `excluded_results`, then call
/// `removals` on the same protection. Err from either step cancels the entire
/// pass, including the input sweep.
pub fn plan(
    program: &Program,
    keep: NonZeroUsize,
    read: Result<&Rows, NoPlan>,
    pages: &BTreeMap<Uuid, Candidates>,
) -> Result<Vec<Removal>, NoPlan> {
    protect(program, keep, read)?.removals(pages)
}
