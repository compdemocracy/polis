//! The comparison's history of a chain, carried in each PCA and k-means
//! result's facts under [`KEY`], so that the comparison with Python reads what
//! a chain did before from the two rows it already reads (the k-means result
//! and the PCA result folded into it) and from no older row.
//!
//! **What is carried** ([`Carried`]): what [`ChainPast`] holds, built when a
//! result is stored (`store::finish`), before the finish's transaction begins,
//! from the job's own previous result's carried history and the facts its step
//! just wrote. A chain's first result builds it from its own facts, its
//! admission's tick and its own manifest. The updates since the seed are the
//! previous result's plus one; the last [`WINDOW`] + 1 entries are this
//! result's own, then the previous result's, newest first; the root's tick
//! and facts are the previous result's. The updates passed over since the seed
//! are computed when it is read, from the result's own tick, as the rows gave
//! them. On a whole history this is the same [`ChainPast`] as counting the
//! chain's rows ([`super::counted`]), which a test holds update by update.
//!
//! **A result stored before the history was carried.** When the previous
//! result has none, the history is rebuilt once from the chain's rows
//! (`Reading::reconstructed`, in the finish's bounded read) and carried from
//! then on. The rows are walked from the previous result down,
//! each required to be the result the one above it names in its run record,
//! to the chain's first result or to a result that carries a whole history:
//! so an update the chain passed over is told from a result removed from the
//! middle, which leaves the history incomplete rather than short. A row with
//! none is rebuilt the same way when the comparison reads it; a row whose
//! carried history is there but does not parse is read as incomplete, never
//! rebuilt in its place.
//!
//! **It is an observation and nothing more.** Building the carried history
//! never fails a math job, never changes its outcome, and is never a reason to
//! keep a chain's older rows. Facts are in no output, no output digest, no run
//! record and no code identity, so nothing the steps decide moves. When it
//! cannot be built whole (the previous result or the chain's rows cannot be
//! read, a statement fails or times out, a stored form does not parse) or the
//! history it would be rebuilt from is cut (a result the chain continued from,
//! its first result or its admission is gone), the result is stored with its
//! history marked incomplete ([`Incomplete`]), and the comparison reads that
//! chain as inside its window (`history_incomplete`) for as long as it stays
//! so. One line says so once the result is stored (the worker writes it after
//! the finish has committed), and only where the mark is new: not again for
//! each later result that carries the same mark along. Where the previous
//! result itself could not be read (its lookup failed, or there was no
//! connection), whether its mark was the same is not known, and the line is
//! written: consecutive results whose lookups fail each log their mark, so
//! the same mark can be logged more than once.
//!
//! **What the read at a finish may cost.** Everything this reads at a finish
//! (the previous result's lookup, and for a rebuild the walk, the first
//! result's admission and its manifest) is one read-only transaction bounded
//! together: at most one page of [`super::WALK_ROWS`] older rows and
//! [`super::FINISH_READ_TIME`] in all, whichever comes first, each statement
//! waiting only for what is left (`super::finishing`). A read that runs out of
//! either stores the result marked [`Incomplete::OverBudget`], which is
//! carried on and never rebuilt: no later result of that chain walks it again,
//! and the chain's next seed starts whole. Both bounds are chosen, not
//! measured.
//!
//! **How long it stays incomplete.** After a read that failed
//! ([`Incomplete::ReadFailed`]), the chain's next result rebuilds it
//! again: on a whole history the next result carries a whole history, one
//! update later. A cut history or an unreadable stored form does not mend
//! itself: what the chain did at its seed is gone, so every later result of
//! that chain stays incomplete, and the chain's next seed starts whole (a
//! chain's first result needs nothing older). Nor does an over-budget one.
//! The short recovery after a failed read stays within the bounds: the next
//! result's walk stops at the nearest result with a whole history, one row
//! below the failed read when that one is whole.
use super::{ChainPast, NotCompared, PastUpdate, WINDOW, finishing};
use crate::jobs::math::admission::Manifest;
use crate::jobs::math::due;
use crate::jobs::math::store::JobContext;
use postgres::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

/// The key of the carried history in a result's facts.
pub const KEY: &str = "chain_past";

/// Why a carried history is not whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Incomplete {
    /// A read failed or took too long, or there was no connection.
    ReadFailed,
    /// The chain's older rows are not all there: its root's result or
    /// admission, or the previous result itself.
    HistoryCut,
    /// A stored form did not parse: a run record, a manifest, a source id, a
    /// row's columns.
    Unreadable,
    /// The read at a finish reached its bound (one page of older rows, or
    /// its time) before the history was whole. Carried on, never rebuilt.
    OverBudget,
}

impl Incomplete {
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadFailed => "read_failed",
            Self::HistoryCut => "history_cut",
            Self::Unreadable => "unreadable",
            Self::OverBudget => "over_budget",
        }
    }

    /// What the comparison's reading of the rows said, as a reason the
    /// history is not whole. (At a finish, `ReadTooSlow` is the allowance
    /// spent, [`Self::OverBudget`]: see `at_finish`.)
    pub fn of(reason: NotCompared) -> Self {
        match reason {
            NotCompared::NoConnection | NotCompared::ReadFailed | NotCompared::ReadTooSlow => {
                Self::ReadFailed
            }
            NotCompared::ResultMissing | NotCompared::ResultMismatch => Self::HistoryCut,
            _ => Self::Unreadable,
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
    /// another type): neither trusted nor rebuilt in its place.
    Unreadable,
    Present(Carried),
}

impl Stored {
    pub fn of(facts: &Value) -> Self {
        match facts.get(KEY) {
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
}

impl Carried {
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
        let root_tick = due::tick_of(&ctx.source_id).ok_or(Incomplete::Unreadable)?;
        let started = match own.reseed {
            None => false,
            Some(_) => Manifest::parse(&ctx.manifest)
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
    /// when that was not whole either, else as the first known update.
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

/// Whether the history after `previous` (what the previous result holds)
/// is rebuilt from the chain's rows: when it holds none, or one that a read
/// that failed left incomplete. A whole history is carried on; a cut,
/// unreadable or over-budget one, or one that does not parse, stays
/// incomplete.
pub fn rebuilds(previous: &Stored) -> bool {
    match previous {
        Stored::Absent => true,
        Stored::Present(c) => c.incomplete == Some(Incomplete::ReadFailed),
        Stored::Unreadable => false,
    }
}

/// The carried history of the result a PCA or k-means job is about to store,
/// with `facts` its step's facts, and the mark it carries when that mark is
/// new here (the previous result held no mark or another one, or could not be
/// read to tell: see the module's notes): what the worker reports once the
/// result is stored. `db` is the worker's connection, or none when there was
/// none to be had. Before the finish's transaction, in one bounded read-only
/// transaction of its own (`super::finishing`): one read of the previous
/// result by its key, and only when that holds no history (or one a failed
/// read left), the rebuild from at most one page of the chain's rows. A
/// chain's first result reads nothing. Never an error, never a panic; a read
/// that fails here leaves the connection for the worker to check before it
/// writes.
pub fn build(
    db: Option<&mut Client>,
    ctx: &JobContext,
    facts: &Value,
) -> (Carried, Option<Incomplete>) {
    let own = PastUpdate::of_facts(ctx.job_id == ctx.root_job_id, facts);
    let after = own.clone();
    catch_unwind(AssertUnwindSafe(|| built(db, ctx, facts, own))).unwrap_or_else(|_| {
        let why = Incomplete::Unreadable;
        (Carried::incomplete(why, None, after), Some(why))
    })
}

fn built(
    db: Option<&mut Client>,
    ctx: &JobContext,
    facts: &Value,
    own: PastUpdate,
) -> (Carried, Option<Incomplete>) {
    // The allowance starts before the first statement.
    let began = Instant::now();
    // Not whole: the mark is reported only where it is new, or where the
    // previous result could not be read to tell.
    let failed = |why: Incomplete, before: Option<&Carried>| {
        let new = before.and_then(|b| b.incomplete) != Some(why);
        (
            Carried::incomplete(why, before, own.clone()),
            new.then_some(why),
        )
    };
    if own.root {
        return match Carried::at_root(ctx, facts) {
            Ok(c) => (c, None),
            Err(why) => failed(why, None),
        };
    }
    let Some(db) = db else {
        return failed(Incomplete::ReadFailed, None);
    };
    let Some(start) = ctx.previous_job_id else {
        return failed(Incomplete::Unreadable, None);
    };
    match finishing(db, &ctx.env, ctx.zid, began, |r| {
        // What the previous result held when the history after it could not
        // be built: `before`, so that an incomplete history counts on from it.
        let (tick, before) = r.previous(ctx, start).map_err(|e| (e, None))?;
        if !rebuilds(&before) {
            return match before {
                Stored::Present(b) => Ok(b),
                _ => Err((NotCompared::ResultUnreadable, None)),
            };
        }
        let before = before.present();
        r.reconstructed(&ctx.chain_key, ctx.root_job_id, start, tick)
            .map_err(|e| (e, before))
    }) {
        Ok(Ok(c)) => (c.then(own.clone()), None),
        Ok(Err((reason, before))) => failed(at_finish(reason), before.as_ref()),
        Err(reason) => failed(at_finish(reason), None),
    }
}

/// Why the read at a finish left the history incomplete: as the comparison
/// reads it ([`Incomplete::of`]), but for the allowance spent
/// (`ReadTooSlow` there means its page or its time ran out), which is
/// [`Incomplete::OverBudget`].
fn at_finish(reason: NotCompared) -> Incomplete {
    match reason {
        NotCompared::ReadTooSlow => Incomplete::OverBudget,
        other => Incomplete::of(other),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
