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
//! result has none, the history is built once by counting the chain's rows up
//! to the previous result (the comparison's own statements, in their own
//! bounded read-only transaction), and carried from then on. A row with none is
//! still read by counting, as before, when the comparison reads it.
//!
//! **It is an observation and nothing more.** Building the carried history
//! never fails a math job, never changes its outcome, and is never a reason to
//! keep a chain's older rows. Facts are in no output, no output digest, no run
//! record and no code identity, so nothing the steps decide moves. When it
//! cannot be built whole (the previous result or the chain's rows cannot be
//! read, a statement fails or times out, a stored form does not parse) or the
//! history it would be counted from is cut (the root's result or admission is
//! gone), the result is stored with its history marked incomplete
//! ([`Incomplete`]), one line is written, and the comparison reads that chain
//! as inside its window (`history_incomplete`) for as long as it stays so.
//!
//! **How long it stays incomplete.** After a read that failed
//! ([`Incomplete::ReadFailed`]), the chain's next result counts the rows
//! again: on a whole history the next result carries a whole history, one
//! update later. A cut history or an unreadable stored form does not mend
//! itself: what the chain did at its seed is gone, so every later result of
//! that chain stays incomplete, and the chain's next seed starts whole (a
//! chain's first result needs nothing older).
use super::{ChainPast, Counted, NotCompared, PastUpdate, WINDOW, counted};
use crate::jobs::math::admission::Manifest;
use crate::jobs::math::due;
use crate::jobs::math::store::JobContext;
use postgres::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use uuid::Uuid;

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
}

impl Incomplete {
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadFailed => "read_failed",
            Self::HistoryCut => "history_cut",
            Self::Unreadable => "unreadable",
        }
    }

    /// What the comparison's reading of the rows said, as a reason the
    /// history is not whole.
    fn of(reason: NotCompared) -> Self {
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

impl Carried {
    /// The history a result's facts carry, or none (stored before the history
    /// was carried, or not of this form).
    pub fn of_facts(facts: &Value) -> Option<Self> {
        facts
            .get(KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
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

    /// The history counted from a chain's rows up to one result.
    pub fn of_counted(counted: Counted) -> Self {
        let past = counted.past;
        Self {
            incomplete: None,
            updates_since_seed: past.updates_since_seed,
            root_tick: Some(counted.root_tick),
            recent: past.recent,
            comments_at_root: past.comments_at_root,
            in_conv_at_root: past.in_conv_at_root,
            root_started_from_an_older_update: past.started_from_an_older_update,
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

/// Whether the history after `previous` (what the previous result carries)
/// is counted from the chain's rows: when it carries none, or one that a read
/// that failed left incomplete. A whole history is carried on; a cut or
/// unreadable one stays incomplete.
pub fn counts_again(previous: Option<&Carried>) -> bool {
    match previous {
        None => true,
        Some(c) => c.incomplete == Some(Incomplete::ReadFailed),
    }
}

/// The carried history of the result a PCA or k-means job is about to store,
/// with `facts` its step's facts, and, when it became incomplete here, why.
/// On the worker's connection, before the finish's transaction: one read of
/// the previous result by its key, and only when that carries no history (or
/// one a failed read left), the comparison's count of the chain's rows in a
/// bounded read-only transaction of its own. Never an error, never a panic.
pub fn build(db: &mut Client, ctx: &JobContext, facts: &Value) -> (Carried, Option<Incomplete>) {
    let own = PastUpdate::of_facts(ctx.job_id == ctx.root_job_id, facts);
    let after = own.clone();
    catch_unwind(AssertUnwindSafe(|| built(db, ctx, facts, own))).unwrap_or_else(|_| {
        let why = Incomplete::Unreadable;
        (Carried::incomplete(why, None, after), Some(why))
    })
}

fn built(
    db: &mut Client,
    ctx: &JobContext,
    facts: &Value,
    own: PastUpdate,
) -> (Carried, Option<Incomplete>) {
    let failed = |why: Incomplete, before: Option<&Carried>, own: PastUpdate| {
        (Carried::incomplete(why, before, own), Some(why))
    };
    if own.root {
        return match Carried::at_root(ctx, facts) {
            Ok(c) => (c, None),
            Err(why) => failed(why, None, own),
        };
    }
    let (tick, before) = match previous(db, ctx) {
        Ok(p) => p,
        Err(why) => return failed(why, None, own),
    };
    if let Some(b) = before.as_ref()
        && !counts_again(Some(b))
    {
        return (b.then(own), None);
    }
    match counted(
        db,
        &ctx.env,
        ctx.zid,
        &ctx.chain_key,
        ctx.root_job_id,
        tick,
        true,
    ) {
        Ok(c) => (Carried::of_counted(c).then(own), None),
        Err(reason) => failed(Incomplete::of(reason), before.as_ref(), own),
    }
}

/// The previous result's tick and carried history: one statement by its key,
/// outside any transaction (the session's own bounds hold it).
fn previous(db: &mut Client, ctx: &JobContext) -> Result<(i64, Option<Carried>), Incomplete> {
    let job = ctx.previous_job_id.ok_or(Incomplete::Unreadable)?;
    let row = db
        .query_opt(
            "SELECT root_job_id,order_key,facts FROM public.math_job_results \
             WHERE env=$1 AND job_id=$2",
            &[&ctx.env, &job],
        )
        .map_err(|_| Incomplete::ReadFailed)?
        .ok_or(Incomplete::HistoryCut)?;
    let columns = || -> Result<(Uuid, i64, Value), postgres::Error> {
        Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
    };
    let (root, tick, facts) = columns().map_err(|_| Incomplete::Unreadable)?;
    if root != ctx.root_job_id || tick >= ctx.order_key {
        return Err(Incomplete::Unreadable);
    }
    Ok((tick, Carried::of_facts(&facts)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
