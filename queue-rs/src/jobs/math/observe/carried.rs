//! The comparison's history of a chain, carried in each PCA and k-means
//! result's facts under [`KEY`], so that the comparison with Python reads what
//! a chain did before from the two rows it already reads (the k-means result
//! and the PCA result folded into it) and from no older row.
//!
//! **What is carried** ([`Carried`]): what [`ChainPast`] holds, built when a
//! result is stored, in memory, from the facts its step just wrote and the
//! history carried by the one result the job continued from: the predecessor
//! the step itself read and checked against its admission (its id, and its
//! output's digest as stored and as computed again) when it bound its inputs.
//! The finish reads nothing for it. A chain's first result builds it from its
//! own facts, its admission's tick and its own manifest. The updates since the
//! seed are the previous result's plus one; the last [`WINDOW`] + 1 entries
//! are this result's own, then the previous result's, newest first; the root's
//! tick and facts are the previous result's. The updates passed over since the
//! seed are computed when it is read, from the result's own tick, as the rows
//! gave them. On a whole history this is the same [`ChainPast`] as counting
//! the chain's rows ([`super::counted`]), which a test holds update by update.
//!
//! **Whole, or not.** A carried history is whole when it has no mark
//! ([`Incomplete`]) and a known root tick ([`Carried::is_whole`]). A result
//! whose predecessor holds no carried history (stored by a release before it)
//! is stored marked [`Incomplete::NotCarried`]; one whose predecessor's history
//! does not parse, or parses without a mark and without a root tick, is marked
//! [`Incomplete::Unreadable`]; a mark the predecessor carries is carried on.
//! Nothing is rebuilt from older rows: a history that is not whole stays so
//! until the chain is seeded again, and the due rule seeds a PCA or k-means
//! chain again at its next update when its newest result's history is not
//! whole (`due`), so this lasts for the jobs already admitted at most.
//!
//! **It is an observation and nothing more.** Building the carried history
//! never fails a math job, never changes its outcome, never adds a database
//! statement to its finish, and is never a reason to keep a chain's older
//! rows. Facts are in no output, no output digest, no run record and no code
//! identity, so nothing the steps decide moves. A history that is not whole is
//! read by the comparison as inside its window (`history_incomplete`), with
//! the line's two counts since the seed null. One line says so once the result
//! is stored (the worker writes it after the finish has committed), and only
//! where the mark is new: not again for each later result that carries the
//! same mark along.
use super::{ALTERNATIVES_UNSEEDED, ChainPast, PastUpdate, RESEEDED_WARM, WINDOW};
use crate::jobs::math::MathKind;
use crate::jobs::math::admission::Manifest;
use crate::jobs::math::due;
use crate::jobs::math::kmeans_start;
pub use crate::jobs::math::kmeans_start::{FirstUpdate, KmeansStart, PYTHON_FIRST_TICK};
use crate::jobs::math::store::JobContext;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The key of the carried history in a result's facts.
pub const KEY: &str = "chain_past";

/// Why a carried history is not whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Incomplete {
    /// A read failed or took too long, or there was no connection. (Written
    /// by an earlier build that read at a finish; still read and carried on.)
    ReadFailed,
    /// The chain's older rows were not all there. (As `ReadFailed`.)
    HistoryCut,
    /// A stored form did not parse: a source id, a manifest, the
    /// predecessor's carried history; or the predecessor the job continued
    /// from was not the one its step bound.
    Unreadable,
    /// The read at a finish reached its bound. (As `ReadFailed`.)
    OverBudget,
    /// The result the job continued from carries no history: it was stored
    /// by a release before histories were carried.
    NotCarried,
}

impl Incomplete {
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadFailed => "read_failed",
            Self::HistoryCut => "history_cut",
            Self::Unreadable => "unreadable",
            Self::OverBudget => "over_budget",
            Self::NotCarried => "not_carried",
        }
    }
}

/// A chain's history as one result carries it (see the module's notes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Carried {
    /// Set when the history is not whole; then the counts since the seed are
    /// a lower bound, the root's tick and facts are not known, and `recent`
    /// holds only the updates since it became so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<Incomplete>,
    /// The chain's results after its first, up to this one.
    pub updates_since_seed: i64,
    /// The tick of the chain's first job.
    pub root_tick: Option<i64>,
    /// This result's entry and at most [`WINDOW`] before it, newest first.
    pub recent: Vec<PastUpdate>,
    /// The chain's first result's `comments` fact.
    pub comments_at_root: Option<i64>,
    /// The chain's first result's `in_conv` fact.
    pub in_conv_at_root: Option<i64>,
    /// The chain's first job was seeded again and its manifest's `pca_start`
    /// is older than the update before it; read only while the first job's
    /// entry is in `recent`.
    pub root_started_from_an_older_update: bool,
}

/// What a result's facts hold under [`KEY`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    /// Nothing: stored before histories were carried (or a kind that carries
    /// none).
    Absent,
    /// Something that is not a carried history (an unknown field, a value of
    /// another type, null): neither trusted nor rebuilt in its place.
    Unreadable,
    Present(Carried),
}

impl Stored {
    /// From a result's whole facts.
    pub fn of(facts: &Value) -> Self {
        Self::of_value(facts.get(KEY))
    }

    /// From the value under [`KEY`] itself, none when the key is not there:
    /// what a statement projecting `facts->'chain_past'` reads (SQL null when
    /// the key is absent).
    pub fn of_value(value: Option<&Value>) -> Self {
        match value {
            None => Self::Absent,
            Some(v) => serde_json::from_value(v.clone()).map_or(Self::Unreadable, Self::Present),
        }
    }

    /// The carried history, when there is one that parses.
    pub fn present(self) -> Option<Carried> {
        match self {
            Self::Present(c) => Some(c),
            _ => None,
        }
    }

    /// A carried history that is whole ([`Carried::is_whole`]); absent,
    /// unreadable or marked is not.
    pub fn is_whole(&self) -> bool {
        matches!(self, Self::Present(c) if c.is_whole())
    }
}

impl Carried {
    /// No mark and a known root tick: the history [`Self::past`] counts.
    pub fn is_whole(&self) -> bool {
        self.incomplete.is_none() && self.root_tick.is_some()
    }

    /// What the comparison reads of it at the result's own tick.
    pub fn past(&self, tick: i64) -> ChainPast {
        match (self.incomplete, self.root_tick) {
            (None, Some(root_tick)) => ChainPast {
                updates_since_seed: self.updates_since_seed,
                skipped_since_seed: (tick - root_tick - self.updates_since_seed).max(0),
                recent: self.recent.clone(),
                comments_at_root: self.comments_at_root,
                in_conv_at_root: self.in_conv_at_root,
                started_from_an_older_update: self.root_started_from_an_older_update
                    && self.recent.iter().any(|u| u.root),
                alternatives_unseeded: false,
                gap_not_found: false,
                reseeded_warm: false,
                other_code: false,
                history_incomplete: false,
            },
            _ => ChainPast {
                updates_since_seed: self.updates_since_seed,
                recent: self.recent.clone(),
                history_incomplete: true,
                ..ChainPast::default()
            },
        }
    }

    /// A chain's first result: from its own facts, its admission's source id
    /// and its own manifest (the bytes its run record names).
    pub fn at_root(ctx: &JobContext, facts: &Value) -> Result<Self, Incomplete> {
        let own = PastUpdate::of_facts(true, facts);
        let root_tick = due::tick_of(ctx.source_id()).ok_or(Incomplete::Unreadable)?;
        let started = match own.reseed {
            None => false,
            Some(_) => Manifest::parse(ctx.manifest())
                .map_err(|_| Incomplete::Unreadable)?
                .pca_start
                .is_some_and(|start| start.math_tick < root_tick - 1),
        };
        Ok(Self {
            incomplete: None,
            updates_since_seed: 0,
            root_tick: Some(root_tick),
            recent: vec![own],
            comments_at_root: facts["comments"].as_i64(),
            in_conv_at_root: facts["in_conv"].as_i64(),
            root_started_from_an_older_update: started,
        })
    }

    /// The history of the result after this one, whose own entry is `own`.
    pub fn then(&self, own: PastUpdate) -> Self {
        let mut recent = vec![own];
        recent.extend(self.recent.iter().take(WINDOW).cloned());
        Self {
            updates_since_seed: self.updates_since_seed + 1,
            recent,
            ..self.clone()
        }
    }

    /// Not whole, for the result whose own entry is `own`: after `before`
    /// when that was marked too, else as the first known update.
    pub fn incomplete(why: Incomplete, before: Option<&Self>, own: PastUpdate) -> Self {
        match before {
            Some(b) if b.incomplete.is_some() && !own.root => Self {
                incomplete: Some(why),
                ..b.then(own)
            },
            _ => Self {
                incomplete: Some(why),
                updates_since_seed: i64::from(!own.root),
                root_tick: None,
                recent: vec![own],
                comments_at_root: None,
                in_conv_at_root: None,
                root_started_from_an_older_update: false,
            },
        }
    }
}

/// Whether the k-means result a job is about to store carries the fact
/// [`ALTERNATIVES_UNSEEDED`]: its chain's first job completed a seed after
/// updates passed over (its own manifest, at the chain's first job), or the
/// result it continued from carries it, as its step bound it. In memory
/// only: no statement, never an error.
pub fn alternatives_unseeded(ctx: &JobContext, previous: Option<&Value>) -> bool {
    if ctx.kind() != MathKind::Kmeans {
        return false;
    }
    if ctx.job_id() == ctx.root_job_id() {
        return Manifest::parse(ctx.manifest()).is_ok_and(|m| m.completes_a_seed());
    }
    previous.is_some_and(|p| p[ALTERNATIVES_UNSEEDED] == true)
}

/// Whether the k-means result a job is about to store carries the fact
/// [`RESEEDED_WARM`]: its chain's first job did not begin cold
/// (`kmeans_start::begins_cold`, from its own manifest, with `first` what
/// the daemon was told of the source of Python's updates; a manifest that
/// does not parse is read as warm), or the result it continued from carries
/// it, as its step bound it. In memory only: no statement, never an error.
pub fn reseeded_warm(ctx: &JobContext, previous: Option<&Value>, first: FirstUpdate) -> bool {
    if ctx.kind() != MathKind::Kmeans {
        return false;
    }
    if ctx.job_id() == ctx.root_job_id() {
        return Manifest::parse(ctx.manifest())
            .map_or(true, |m| !kmeans_start::begins_cold(&m, first));
    }
    previous.is_some_and(|p| p[RESEEDED_WARM] == true)
}

/// The carried history of the result a PCA or k-means job is about to store,
/// with `facts` its step's facts and `previous` the facts of the result it
/// continued from, as its step bound them (none for a chain's first job, or
/// when the step bound no such result), and the mark it carries when that mark
/// is new here (the previous result held no mark or another one): what the
/// worker reports once the result is stored. In memory only: no statement.
/// Never an error, never a panic.
pub fn build(
    ctx: &JobContext,
    previous: Option<&Value>,
    facts: &Value,
) -> (Carried, Option<Incomplete>) {
    let own = PastUpdate::of_facts(ctx.job_id() == ctx.root_job_id(), facts);
    let after = own.clone();
    catch_unwind(AssertUnwindSafe(|| built(ctx, previous, facts, own))).unwrap_or_else(|_| {
        let why = Incomplete::Unreadable;
        (Carried::incomplete(why, None, after), Some(why))
    })
}

fn built(
    ctx: &JobContext,
    previous: Option<&Value>,
    facts: &Value,
    own: PastUpdate,
) -> (Carried, Option<Incomplete>) {
    if own.root {
        return match Carried::at_root(ctx, facts) {
            Ok(c) => (c, None),
            Err(why) => (Carried::incomplete(why, None, own), Some(why)),
        };
    }
    let before = previous.map_or(Stored::Unreadable, Stored::of);
    match before {
        Stored::Present(b) if b.is_whole() => (b.then(own), None),
        Stored::Present(b) => match b.incomplete {
            // Carried on: not new here.
            Some(why) => (Carried::incomplete(why, Some(&b), own), None),
            // No mark and no root tick: not a history that can be counted.
            None => {
                let why = Incomplete::Unreadable;
                (Carried::incomplete(why, Some(&b), own), Some(why))
            }
        },
        Stored::Absent => {
            let why = Incomplete::NotCarried;
            (Carried::incomplete(why, None, own), Some(why))
        }
        Stored::Unreadable => {
            let why = Incomplete::Unreadable;
            (Carried::incomplete(why, None, own), Some(why))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
