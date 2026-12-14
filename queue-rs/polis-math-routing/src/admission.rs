//! Acting on what is due: ending a chain, then capturing the update,
//! decoding it, and admitting the job in one transaction, or storing the
//! refusal.
//!
//! The capture is routing's own (`crate::capture`: the seven keys the plan
//! reads, no participant id), read on the read pool's capture session (one
//! statement, released before anything is decoded) and bound at admission:
//! it is decoded from the very bytes that are stored, and the admitting
//! transaction stores those bytes once in `math_job_inputs` by their
//! SHA-256, stores the admission manifest (the capture's digest, `math_tick`,
//! T, the previous job's id and output digest or none, the rule and its
//! digest, the skipped updates, k, the code identity this build carries, the
//! storage convention), enqueues the job with the manifest's digest as its
//! input, and records the chain link; its source id is
//! `tick:<math_tick>;capture:<sha256>`. The run reads exactly what was bound.
//! A root due only because the chain's newest job was lost (`crate::due`) also
//! names this build there, `;again:<build>`, so this build admits it once.
//!
//! A chain record is locked `FOR SHARE` by the admission and an admission
//! never lands in a chain that is not active; two admitters of one update
//! leave one job, because 000051's unique keys on the chain links, (root,
//! source id) and (root, previous), roll the second one back whole, and it
//! returns the first one's job (the math worker's `store::admit`).
//!
//! Every chain record change here is one guarded `UPDATE` that names the
//! state the due query read, so a stale view changes nothing.
use crate::capture::{CaptureError, ROUTING_CAPTURE_SCHEMA, RoutingCapture};
use crate::decode;
use crate::due::{self, ChainView, Decision, Due, End, Start};
use crate::read_pool::{ReadPool, Session};
use crate::settings::{RoutingSettings, rule_hex};
use crate::{CODE_DIGEST, KIND};
use anyhow::{Result, anyhow};
use polis_pca_kmeans::votes::StorageConvention;
use polis_queue_adapter::jobs::math::admission::{Contention, LOCK_HELD_PREFIX};
use polis_queue_adapter::jobs::math::pace::Pace;
use polis_queue_adapter::jobs::math::store::{
    self, Admit, AdmitRequest, ChainKey, ChainState, LockedAdmit, RefusedInput,
};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::{
    TIMED_OUT, described, of_the_database, of_the_document, sql_state,
};
use polis_routing_plan::RuleConfig;
use postgres::{Client, GenericClient, IsolationLevel, Transaction};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The schema of the admission manifest of a routing weights job.
pub const ADMISSION_SCHEMA: &str = "polis-math.routing-admission/1";
/// Version 2 admission manifest carrying nullable `modified` alongside `t`.
pub const ADMISSION_SCHEMA_V1: &str = "polis-math.routing-admission/1";
pub const ADMISSION_SCHEMA_V2: &str = "polis-math.routing-admission/2";

/// The queue priority of a routing weights job.
pub const PRIORITY: i16 = 1;

/// A terminal step failure stops the chain. Lost jobs have separate bounded recovery.
pub const MAX_ATTEMPTS: i32 = 1;

/// A job admitted (or found already admitted) for one update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub zid: i32,
    pub chain_key: ChainKey,
    pub job_id: Uuid,
    pub root_job_id: Uuid,
    pub previous_job_id: Option<Uuid>,
    pub math_tick: i64,
    pub source_id: String,
    pub capture_digest: String,
    pub manifest_digest: String,
    /// The Python updates between the previous job's tick and this one's.
    pub skipped_updates: i64,
    /// True when this build does a lost job's update again.
    pub after_a_lost_job: bool,
    /// False when another admitter had admitted the same update first.
    pub new: bool,
}

/// An update refused, stored on a chain record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub zid: i32,
    pub chain_key: ChainKey,
    pub math_tick: i64,
    pub source_id: String,
    pub reason: String,
    /// The chain the refusal is recorded on.
    pub root_job_id: Uuid,
}

impl Refused {
    /// Whether the statement that read it ran out of its time.
    pub fn timed_out(&self) -> bool {
        self.source_id.ends_with(&format!(";unread:{TIMED_OUT}"))
    }
}

/// What acting on one due chain did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Only a chain was ended (no new update to take yet).
    Ended,
    Admitted(Admitted),
    Refused(Refused),
    /// Nothing written: the stored state moved since the due query, or the
    /// row is gone; the next due query reads it again.
    Skipped(String),
}

/// One due chain acted on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acted {
    pub zid: i32,
    pub chain_key: ChainKey,
    /// The chain ended first, if one was.
    pub ended: Option<End>,
    pub outcome: Outcome,
}

/// Everything one pass did, in the order it was done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub acted: Vec<Acted>,
    /// Selected roots whose dead job has no readable queue disposition.
    pub unavailable: Vec<(i32, ChainKey, Uuid)>,
    /// Chains whose action failed, with the error; the next pass reads them
    /// again.
    pub failed: Vec<(i32, ChainKey, String)>,
    /// The database's own failure (a statement that ran out of its time, a
    /// lost connection, a shutdown, too many connections), by its SQLSTATE:
    /// the pass ended there. The loop waits longer before it asks again.
    pub database: Option<String>,
}

impl PassReport {
    pub fn admitted(&self) -> Vec<&Admitted> {
        self.acted
            .iter()
            .filter_map(|a| match &a.outcome {
                Outcome::Admitted(x) => Some(x),
                _ => None,
            })
            .collect()
    }

    pub fn refused(&self) -> Vec<&Refused> {
        self.acted
            .iter()
            .filter_map(|a| match &a.outcome {
                Outcome::Refused(x) => Some(x),
                _ => None,
            })
            .collect()
    }
}

/// One pass: the due query on the read pool, then each due chain acted on,
/// oldest waiting update first. A chain whose action fails is reported and
/// the pass goes on; a failure of the database itself ends it
/// (`PassReport::database`).
pub fn pass(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
) -> Result<PassReport> {
    pass_paced(db, pool, settings, &mut Pace::none())
}

/// One chain, as the log names it and `Pace` sets it aside: one conversation
/// has a chain per rule.
pub fn about(zid: i32, key: &ChainKey) -> String {
    format!(
        "{} for conversation {zid} (chain key {})",
        KIND.name(),
        key.as_str()
    )
}

/// `pass`, waiting after each piece of database work (the due query, each
/// chain acted on, whether it succeeded or not) as `pace` says, with no
/// transaction open. It ends early when the wait says to stop, and once it has
/// used its database time (`Pace::pass_is_over`); what is left is due again at
/// the next due query. What fails is set aside for a while, so that the next
/// passes get past it.
pub fn pass_paced(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    pace: &mut Pace,
) -> Result<PassReport> {
    let mode = store::detect_routing_schema_mode(db)?;
    pass_with_mode(
        db,
        pool,
        settings,
        pace,
        &mut Repairs::default(),
        mode,
        &crate::HeadRuntime::default(),
    )
}

#[derive(Default)]
pub struct Repairs {
    pub pending: VecDeque<Due>,
    /// The retained terminal roots from a complete survey. A continuation
    /// pass does not observe the other keys.
    pub observed: Option<BTreeSet<(i32, ChainKey, Uuid)>>,
    pub contention: Contention,
}

/// Deferred repairs are scheduling hints only. Begin a fresh pass with the
/// guarded writer read, before spending its budget surveying every key again.
pub(crate) fn pass_with_repairs(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    pace: &mut Pace,
    repairs: &mut Repairs,
) -> Result<PassReport> {
    pace.begin_pass();
    repairs.observed = None;
    let mut report = PassReport::default();
    let mut work = if repairs.pending.is_empty() {
        discover(db, pool, settings, pace, repairs, &mut report)?.into_iter()
    } else {
        Vec::new().into_iter()
    };
    if report.database.is_some() {
        return Ok(report);
    }
    while !pace.pass_is_over() {
        let Some(d) = repairs.pending.pop_front().or_else(|| work.next()) else {
            break;
        };
        let about = about(d.view.zid, &d.view.chain_key);
        if pace.is_aside(&about) {
            continue;
        }
        let started = Instant::now();
        let acted = act_with_contention(db, pool, settings, &d, &mut repairs.contention);
        let lock_wait = acted.as_ref().map_or(Duration::ZERO, |(_, w)| *w);
        let go_on = pace.after(started.elapsed().saturating_sub(lock_wait));
        match acted {
            Ok((acted, _)) => {
                pace.is_well(&about);
                let slow = matches!(&acted.outcome, Outcome::Refused(r) if r.timed_out());
                if d.end.is_some() || d.start.is_some() {
                    report.acted.push(acted);
                }
                if slow {
                    // Refused as any other, and not tried again; but the next
                    // document would most likely run out of its time too.
                    report.database = Some(format!("SQLSTATE {TIMED_OUT}"));
                    break;
                }
            }
            Err(e) => {
                let why = described(&e);
                pace.set_aside(about, why.clone());
                if let Some(theirs) = of_the_database(&e) {
                    report.database = Some(theirs);
                    break;
                }
                report
                    .failed
                    .push((d.view.zid, d.view.chain_key.clone(), why));
            }
        }
        if !go_on {
            break;
        }
    }
    Ok(report)
}

fn discover(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    pace: &mut Pace,
    repairs: &mut Repairs,
    report: &mut PassReport,
) -> Result<Vec<Due>> {
    let started = Instant::now();
    // One statement for the whole list; a list that cannot be read is asked
    // for again by the next pass, after the loop's longer wait.
    let views = pool
        .session(Session::Due)
        .and_then(|read| due::read_views(read, settings));
    let go_on = pace.after(started.elapsed());
    let views = views?;
    if !go_on {
        return Ok(Vec::new());
    }
    let jobs: Vec<_> = views
        .iter()
        .filter_map(unresolved_tail)
        .map(|(_, tail)| tail.job_id)
        .collect();
    let mut errors = HashMap::new();
    if !jobs.is_empty() {
        let started = Instant::now();
        let result = queue_dispositions(db, &settings.env, &jobs);
        if !pace.after(started.elapsed()) {
            return Ok(Vec::new());
        }
        match result {
            Ok(found) => errors = found,
            Err(e) => report.database = Some(described(&e)),
        }
    }
    let mut work = Vec::new();
    let mut observed = BTreeSet::new();
    for view in views {
        let unresolved = unresolved_tail(&view);
        let code = unresolved.and_then(|(_, tail)| errors.get(&tail.job_id));
        if let Some(chain) = &view.chain
            && (chain.missing_dead_tail || (unresolved.is_some() && code.is_none()))
        {
            report
                .unavailable
                .push((view.zid, view.chain_key, chain.root_job_id));
            continue;
        }
        if let Some((chain, _)) = unresolved
            && code.is_some_and(|c| !recoverable(c))
        {
            // Repair under the same lock used before a rewind or root.
            observed.insert((view.zid, view.chain_key.clone(), chain.root_job_id));
            repairs.pending.push_back(Due {
                view,
                end: None,
                start: None,
            });
        } else if let Decision::Act { end, start } =
            due::decide(&view, settings.every_updates, CODE_DIGEST)
        {
            work.push(Due { view, end, start });
        }
    }
    repairs.observed = Some(observed);
    Ok(work)
}

/// Acts on one due chain: ends it first if the rule says so, then captures,
/// decodes and admits (or stores the refusal).
pub fn act(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    due: &Due,
) -> Result<Acted> {
    let mut contention = Contention::default();
    Ok(act_with_contention(db, pool, settings, due, &mut contention)?.0)
}

/// Like [`act`], tracking consecutive conversation-lock skips across passes
/// and returning lock-wait duration separately so pacing does not multiply it.
pub fn act_with_contention(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    due: &Due,
    contention: &mut Contention,
) -> Result<(Acted, Duration)> {
    let view = &due.view;
    let acted = |ended: Option<End>, outcome| Acted {
        zid: view.zid,
        chain_key: view.chain_key.clone(),
        ended,
        outcome,
    };
    let mut lock_wait = Duration::ZERO;
    if due.end.is_some() || unresolved_tail(view).is_some() {
        let mut tx = match checked_transaction(db, settings, due, None, contention, &mut lock_wait)?
        {
            Checked::Ready(tx) => tx,
            Checked::Moved => return Ok((acted(None, moved()), lock_wait)),
            Checked::LockHeld(n) => {
                return Ok((
                    acted(
                        None,
                        Outcome::Skipped(format!("{LOCK_HELD_PREFIX} (skip {n})")),
                    ),
                    lock_wait,
                ));
            }
        };
        if let Some(end) = &due.end
            && !end_chain(&mut tx, &settings.env, end)?
        {
            return Ok((acted(None, moved()), lock_wait));
        }
        tx.commit()?;
    }
    let ended = due.end.clone();
    let Some(start) = &due.start else {
        return Ok((acted(ended, Outcome::Ended), lock_wait));
    };
    let rule = *settings
        .rule_of(view.zid, &view.chain_key)
        .ok_or_else(|| anyhow!("routing_chain_not_listed"))?;
    let read = RoutingCapture::read(
        pool.session(Session::Capture)?,
        view.zid,
        &settings.math_env,
        settings.max_capture_bytes,
    );
    let capture = match read {
        Ok(c) => c,
        Err(CaptureError::Absent) => {
            return Ok((
                acted(ended, Outcome::Skipped("no math_main row".into())),
                lock_wait,
            ));
        }
        Err(CaptureError::Uncommitted { .. }) => {
            return Ok((
                acted(ended, Outcome::Skipped("uncommitted math".into())),
                lock_wait,
            ));
        }
        Err(CaptureError::TooLarge {
            bytes,
            limit,
            math_tick,
        }) => {
            if !still_due(due, math_tick, settings) {
                return Ok((
                    acted(ended, Outcome::Skipped(no_newer(math_tick))),
                    lock_wait,
                ));
            }
            let refused = refuse(
                db,
                settings,
                due,
                start,
                math_tick,
                &format!("tick:{math_tick};too-large:{bytes}"),
                &format!("capture_too_large: {bytes} bytes, limit {limit}"),
                &rule,
                contention,
                &mut lock_wait,
            )?;
            return Ok((acted(ended, refused), lock_wait));
        }
        Err(CaptureError::Shape { field, math_tick }) => {
            // The tick the capture read, as for any other refusal.
            if !still_due(due, math_tick, settings) {
                return Ok((
                    acted(ended, Outcome::Skipped(no_newer(math_tick))),
                    lock_wait,
                ));
            }
            let refused = refuse(
                db,
                settings,
                due,
                start,
                math_tick,
                &format!("tick:{math_tick};shape:{field}"),
                &format!("capture_shape: {field}"),
                &rule,
                contention,
                &mut lock_wait,
            )?;
            return Ok((acted(ended, refused), lock_wait));
        }
        Err(CaptureError::Database(e)) if of_the_document(&e) => {
            // The database could not read this document (the statement ran
            // out of its time, or the bytes are not what it reads): a refused
            // update like any other, so it is not read again at the next
            // pass. The failed statement gave no tick, so the refusal names
            // the due query's; a newer update Python wrote in between is
            // above it and is tried on its own.
            let Some(tick) = view.math_tick else {
                return Err(anyhow!("routing_refusal_without_tick"));
            };
            let code = sql_state(&e).unwrap_or("none");
            let refused = refuse(
                db,
                settings,
                due,
                start,
                tick,
                &format!("tick:{tick};unread:{code}"),
                &format!("capture_unreadable: SQLSTATE {code}"),
                &rule,
                contention,
                &mut lock_wait,
            )?;
            return Ok((acted(ended, refused), lock_wait));
        }
        Err(CaptureError::Database(e)) => {
            return Err(anyhow::Error::new(e).context("routing_capture_database"));
        }
    };
    let tick = capture.math_tick();
    if !still_due(due, tick, settings) {
        return Ok((acted(ended, Outcome::Skipped(no_newer(tick))), lock_wait));
    }
    // What is stored is what is decoded: the capture read back from the
    // bytes the admission stores, as the run will read it.
    let stored = capture.canonical_bytes();
    let capture = RoutingCapture::from_stored(&stored)?;
    if let Err(refusal) = decode::frames(&capture, &rule, &settings.source_limits) {
        let refused = refuse(
            db,
            settings,
            due,
            start,
            tick,
            &capture.source_id(),
            &format!("capture_refused: {}", decode::refusal_name(&refusal)),
            &rule,
            contention,
            &mut lock_wait,
        )?;
        return Ok((acted(ended, refused), lock_wait));
    }
    let outcome = admit(
        db,
        settings,
        due,
        start,
        &capture,
        &stored,
        &rule,
        contention,
        &mut lock_wait,
    )?;
    Ok((acted(ended, outcome), lock_wait))
}

fn no_newer(tick: i64) -> String {
    format!("the captured math_tick {tick} is not due for this chain")
}

/// Whether the rule still starts the same job when the captured tick
/// replaces the due query's: the capture may be newer (Python wrote in
/// between: the captured tick is the job's), or, on a replica behind the due
/// query's view, no newer than the chain already took (refused).
pub fn still_due(due: &Due, captured_tick: i64, settings: &RoutingSettings) -> bool {
    let mut view: ChainView = due.view.clone();
    view.math_tick = Some(captured_tick);
    if let (Some(end), Some(chain)) = (&due.end, view.chain.as_mut()) {
        chain.state = match end {
            End::Stop { .. } => ChainState::Stopped,
            End::Supersede { .. } => ChainState::Superseded,
        };
    }
    match due::decide(&view, settings.every_updates, CODE_DIGEST) {
        Decision::Act {
            start: Some(start), ..
        } => Some(&start) == due.start.as_ref(),
        _ => false,
    }
}

fn moved() -> Outcome {
    Outcome::Skipped("the chain moved since the due query".into())
}

fn unresolved_tail(view: &ChainView) -> Option<(&due::ChainRead, &due::Tail)> {
    let chain = view.chain.as_ref()?;
    let tail = chain.tail.as_ref()?;
    (chain.state != ChainState::Superseded
        && !chain.missing_dead_tail
        && chain.last_failure_reason.is_none()
        && tail.state.as_deref() == Some("dead"))
    .then_some((chain, tail))
}

/// The due session has only the math reader grants. Look up unresolved
/// dispositions together on the executor connection, without locking rows.
fn queue_dispositions(db: &mut Client, env: &str, jobs: &[Uuid]) -> Result<HashMap<Uuid, String>> {
    let rows = db.query(
        "SELECT job, v->>'last_error_code' FROM unnest($2::uuid[]) job
         CROSS JOIN LATERAL public.pd_job_view($1,job) v
         WHERE v->>'state'='dead' AND nullif(v->>'last_error_code','') IS NOT NULL",
        &[&env, &jobs],
    )?;
    let mut errors = HashMap::new();
    for row in rows {
        errors.insert(row.try_get(0)?, row.try_get(1)?);
    }
    Ok(errors)
}

fn recoverable(code: &str) -> bool {
    code == "lease_expired" || due::LOST_REASONS.contains(&code)
}

/// The queue may have been written by an older worker in a separate
/// transaction. A missing or unreadable answer cannot authorize a repeat.
fn reconcile_dead(tx: &mut Transaction<'_>, env: &str, view: &ChainView) -> Result<bool> {
    let Some((chain, tail)) = unresolved_tail(view) else {
        return Ok(false);
    };
    let code: Option<String> = tx.query_one(
        "SELECT v->>'last_error_code' FROM public.pd_job_view($1,$2) v WHERE v->>'state'='dead'",
        &[&env, &tail.job_id],
    )?.try_get(0)?;
    let code = code
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("routing_dead_job_without_disposition"))?;
    if recoverable(&code) {
        return Ok(false);
    }
    tx.execute(
        "UPDATE public.math_job_chains SET state='stopped', last_failure_reason=$3,
         state_reason=$4, updated_at=clock_timestamp() WHERE env=$1 AND root_job_id=$2",
        &[
            &env,
            &chain.root_job_id,
            &code,
            &format!("job {} is dead: {code}", tail.job_id),
        ],
    )?;
    Ok(true)
}

/// Validate the original decision before ending its predecessor, or validate
/// a captured root after that end. Serialize even an absent predecessor:
/// a row lock alone cannot protect the first root. The lock ends with this
/// transaction and covers only this environment, conversation and rule.
enum Checked<'a> {
    Ready(Transaction<'a>),
    Moved,
    LockHeld(u32),
}

fn checked_transaction<'a>(
    db: &'a mut Client,
    settings: &RoutingSettings,
    due: &Due,
    captured: Option<i64>,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Checked<'a>> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(store::BOUNDS)?;
    // Acquire the shared conversation advisory lock FIRST (before the
    // routing_weights chain lock) so math retention and routing admissions
    // serialize consistently without conflicting on shared inputs.
    let started = Instant::now();
    let granted = if contention.should_wait(due.view.zid) {
        store::lock_conversation_wait(
            &mut tx,
            &settings.env,
            due.view.zid,
            store::CONVERSATION_LOCK_WAIT_MS,
        )?
    } else {
        store::try_lock_conversation(&mut tx, &settings.env, due.view.zid)?
    };
    *lock_wait = lock_wait.saturating_add(started.elapsed());
    if !granted {
        drop(tx);
        return Ok(Checked::LockHeld(contention.record_miss(due.view.zid)));
    }
    contention.record_grant(due.view.zid);
    let key = due.view.chain_key.as_str();
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array(
         'routing_weights', $1::text, $2::integer, $3::text)::text, 0))",
        &[&settings.env, &due.view.zid, &key],
    )?;
    let mut expected = due.view.chain.clone();
    if let Some(chain) = &mut expected {
        if let Some(tail) = &chain.tail {
            store::lock_routing_job(&mut tx, &settings.env, tail.job_id)?;
        }
        // A failure, sweep or operator re-arm can change this row without
        // taking the admission lock. Read it in a fresh snapshot after locking.
        tx.query_opt(
            "SELECT root_job_id FROM public.math_job_chains
            WHERE env=$1 AND root_job_id=$2 FOR NO KEY UPDATE",
            &[&settings.env, &chain.root_job_id],
        )?;
        if captured.is_some() {
            match &due.end {
                Some(End::Stop { .. }) => chain.state = ChainState::Stopped,
                Some(End::Supersede { .. }) => chain.state = ChainState::Superseded,
                None => {}
            }
        }
    }
    let mut view = due::read_chains(
        &mut tx,
        settings,
        &[(due.view.zid, due.view.chain_key.clone())],
    )?
    .pop()
    .ok_or_else(|| anyhow!("routing_key_missing"))?;
    if view.chain != expected {
        return Ok(Checked::Moved);
    }
    if reconcile_dead(&mut tx, &settings.env, &view)? {
        tx.commit()?;
        return Ok(Checked::Moved);
    }
    let decision = |v: &ChainView| due::decide(v, settings.every_updates, CODE_DIGEST);
    let wanted = Decision::Act {
        end: if captured.is_some() {
            None
        } else {
            due.end.clone()
        },
        start: due.start.clone(),
    };
    if decision(&view) != wanted {
        return Ok(Checked::Moved);
    }
    if let Some(tick) = captured {
        view.math_tick = Some(tick);
        if decision(&view) != wanted {
            return Ok(Checked::Moved);
        }
    }
    Ok(Checked::Ready(tx))
}

/// Ends a chain as the due query saw it: only if it is still active and
/// its newest job is still the one the query read (and, for a stop, that job
/// is still dead or cancelled). The chain's queued jobs are then cancelled
/// by the math worker's ended-chain sweep; the claim never starts a job of a
/// chain that is not active.
pub fn end_chain(db: &mut impl GenericClient, env: &str, end: &End) -> Result<bool> {
    let (root, tail, state, reason, extra) = match end {
        End::Stop {
            root_job_id,
            tail_job_id,
            reason,
        } => (
            root_job_id,
            tail_job_id,
            "stopped",
            reason,
            " AND EXISTS (SELECT 1 FROM public.polis_queue_jobs q WHERE q.env = $1 \
               AND q.job_id = $4 AND q.state IN ('dead','cancelled'))",
        ),
        End::Supersede {
            root_job_id,
            tail_job_id,
            reason,
        } => (root_job_id, tail_job_id, "superseded", reason,
            " AND NOT EXISTS (SELECT 1 FROM public.polis_queue_jobs q WHERE q.env=$1 AND q.job_id=$4
                              AND q.state IN ('dead','cancelled'))"),
    };
    let reason: String = reason.chars().take(256).collect();
    let n = db.execute(
        &format!(
            "UPDATE public.math_job_chains SET state = $3, state_reason = $5, \
             updated_at = clock_timestamp() \
             WHERE env = $1 AND root_job_id = $2 AND state = 'active' \
             AND EXISTS (SELECT 1 FROM public.math_job_admissions a \
               WHERE a.env = $1 AND a.root_job_id = $2 AND a.job_id = $4) \
             AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
               WHERE b.env = $1 AND b.root_job_id = $2 AND b.previous_job_id = $4){extra}"
        ),
        &[&env, root, &state, tail, &reason],
    )?;
    Ok(n == 1)
}

fn manifest(
    settings: &RoutingSettings,
    view: &ChainView,
    rule: &RuleConfig,
    previous: Value,
    capture: Value,
    refused: Value,
    skipped_updates: i64,
) -> Vec<u8> {
    canonical_json(&json!({
        "schema": ADMISSION_SCHEMA,
        "kind": crate::KIND.name(),
        "zid": view.zid,
        "math_env": settings.math_env,
        "chain_key": view.chain_key.as_str(),
        "rule": {"text": rule.to_plain(), "sha256": rule_hex(rule)},
        "capture": capture,
        "refused": refused,
        "previous": previous,
        "skipped_updates": skipped_updates,
        "every_updates": settings.every_updates,
        "code_digest": CODE_DIGEST,
        // The storage convention the capture's update was computed under,
        // named through the convention module; no vote is read here.
        "storage_agree": StorageConvention::CURRENT.agree,
    }))
}

/// Admits the job for one captured update: the capture's bytes (`stored`,
/// the ones it was decoded from) stored by their digest and the manifest, in
/// one transaction with the queue's admission.
#[allow(clippy::too_many_arguments)]
fn admit(
    db: &mut Client,
    settings: &RoutingSettings,
    due: &Due,
    start: &Start,
    capture: &RoutingCapture,
    stored: &[u8],
    rule: &RuleConfig,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Outcome> {
    let view = &due.view;
    let tick = capture.math_tick();
    let (previous, expected_previous, skipped) = match start {
        Start::Root => (Value::Null, None, 0),
        Start::After(p) => (
            json!({"job_id": p.job_id.to_string(), "output_sha256": p.output_sha256,
                   "math_tick": p.tick}),
            Some(p.job_id),
            (tick - p.tick - 1).max(0),
        ),
    };
    let capture_digest = polis_queue_adapter::math::sha256_hex(stored);
    let body = manifest(
        settings,
        view,
        rule,
        previous,
        json!({"sha256": capture_digest, "schema": ROUTING_CAPTURE_SCHEMA, "math_tick": tick,
               "t": capture.t()}),
        Value::Null,
        skipped,
    );
    let again = match start {
        Start::Root => due::again(due, tick, settings.every_updates, CODE_DIGEST),
        Start::After(_) => None,
    };
    let after_a_lost_job = again.is_some();
    let source_id = format!(
        "tick:{tick};capture:{capture_digest}{}",
        again.unwrap_or_default()
    );
    let inputs: [&[u8]; 1] = [stored];
    let req = AdmitRequest {
        zid: view.zid,
        kind: crate::KIND,
        chain_key: &view.chain_key,
        source_id: &source_id,
        order_key: tick,
        code_digest: CODE_DIGEST,
        priority: PRIORITY,
        max_attempts: MAX_ATTEMPTS,
        manifest: &body,
        expected_previous,
        inputs: &inputs,
        refused: None,
    };
    let admitted = match start {
        Start::After(p) => {
            let wait_ms = contention
                .should_wait(view.zid)
                .then_some(store::CONVERSATION_LOCK_WAIT_MS);
            let started = Instant::now();
            let bound: Vec<(Uuid, String)> = p
                .output_sha256
                .clone()
                .map(|s| (p.job_id, s))
                .into_iter()
                .collect();
            let res = store::admit_locked(db, &settings.env, &req, &bound, wait_ms)?;
            if wait_ms.is_some() || matches!(res, LockedAdmit::LockHeld) {
                *lock_wait = lock_wait.saturating_add(started.elapsed());
            }
            match res {
                LockedAdmit::Admitted(a) => {
                    contention.record_grant(view.zid);
                    Some(a)
                }
                LockedAdmit::Stale(_) => {
                    contention.record_grant(view.zid);
                    None
                }
                LockedAdmit::BoundMissing => {
                    contention.record_grant(view.zid);
                    return Ok(Outcome::Skipped(
                        "a result this admission is bound to is gone".into(),
                    ));
                }
                LockedAdmit::LockHeld => {
                    let n = contention.record_miss(view.zid);
                    return Ok(Outcome::Skipped(format!("{LOCK_HELD_PREFIX} (skip {n})")));
                }
            }
        }
        Start::Root => {
            match checked_transaction(db, settings, due, Some(tick), contention, lock_wait)? {
                Checked::Ready(tx) => admit_root(tx, &settings.env, &req)?,
                Checked::Moved => return Ok(moved()),
                Checked::LockHeld(n) => {
                    return Ok(Outcome::Skipped(format!("{LOCK_HELD_PREFIX} (skip {n})")));
                }
            }
        }
    };
    Ok(match admitted {
        Some(a) => Outcome::Admitted(Admitted {
            zid: view.zid,
            chain_key: view.chain_key.clone(),
            job_id: a.job_id,
            root_job_id: a.root_job_id,
            previous_job_id: a.previous_job_id,
            math_tick: tick,
            source_id,
            capture_digest,
            manifest_digest: polis_queue_adapter::math::sha256_hex(&body),
            skipped_updates: skipped,
            after_a_lost_job,
            new: a.new,
        }),
        None => moved(),
    })
}

/// A contending admission invalidates this decision. The next poll starts
/// from the committed predecessor and no part of this transaction survives.
fn admit_root(
    mut tx: Transaction<'_>,
    env: &str,
    req: &AdmitRequest<'_>,
) -> Result<Option<store::Admitted>> {
    match store::admit_in_transaction(&mut tx, env, req) {
        Ok(Admit::Admitted(a)) => {
            tx.commit()?;
            Ok(Some(a))
        }
        Ok(Admit::Stale(_)) => Ok(None),
        Err(e) if store::is_admission_retry(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Stores a refused update: on the active chain's record when the job
/// would have continued it; on the ended chain's record when the chain is
/// due again only because the tick moved on (`due::refusal_home`); else (no
/// chain for the key, a tick that went down, a new code identity) as a new
/// chain's root that is stopped from the start with the refusal on its
/// record (its job is never claimed and the ended-chain sweep cancels it).
/// Either way the next due query reads it and the same update is not read
/// again, and repeated refusals after a chain has ended add no chain and no
/// queue job.
#[allow(clippy::too_many_arguments)]
fn refuse(
    db: &mut Client,
    settings: &RoutingSettings,
    due: &Due,
    start: &Start,
    tick: i64,
    source_id: &str,
    reason: &str,
    rule: &RuleConfig,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Outcome> {
    let view = &due.view;
    let source_id: String = source_id.chars().take(256).collect();
    let reason: String = reason.chars().take(256).collect();
    let refused = |root_job_id| {
        Outcome::Refused(Refused {
            zid: view.zid,
            chain_key: view.chain_key.clone(),
            math_tick: tick,
            source_id: source_id.clone(),
            reason: reason.clone(),
            root_job_id,
        })
    };
    match start {
        Start::After(p) => {
            let mut tx = db
                .build_transaction()
                .isolation_level(IsolationLevel::ReadCommitted)
                .start()?;
            tx.batch_execute(store::BOUNDS)?;
            let started = Instant::now();
            let granted = if contention.should_wait(view.zid) {
                store::lock_conversation_wait(
                    &mut tx,
                    &settings.env,
                    view.zid,
                    store::CONVERSATION_LOCK_WAIT_MS,
                )?
            } else {
                store::try_lock_conversation(&mut tx, &settings.env, view.zid)?
            };
            *lock_wait = lock_wait.saturating_add(started.elapsed());
            if !granted {
                drop(tx);
                let n = contention.record_miss(view.zid);
                return Ok(Outcome::Skipped(format!("{LOCK_HELD_PREFIX} (skip {n})")));
            }
            contention.record_grant(view.zid);
            let n = tx.execute(
                "UPDATE public.math_job_chains SET refused_order_key = $3, refused_source_id = $4, \
                 refused_reason = $5, updated_at = clock_timestamp() \
                 WHERE env = $1 AND root_job_id = $2 AND state = 'active' \
                 AND (refused_order_key IS NULL OR refused_order_key < $3) \
                 AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
                   WHERE b.env = $1 AND b.root_job_id = $2 AND b.previous_job_id = $6)",
                &[
                    &settings.env,
                    &p.root_job_id,
                    &tick,
                    &source_id,
                    &reason,
                    &p.job_id,
                ],
            )?;
            if n == 1 {
                tx.commit()?;
                Ok(refused(p.root_job_id))
            } else {
                tx.rollback()?;
                Ok(Outcome::Skipped(
                    "the chain moved since the due query".into(),
                ))
            }
        }
        Start::Root => {
            let mut tx =
                match checked_transaction(db, settings, due, Some(tick), contention, lock_wait)? {
                    Checked::Ready(tx) => tx,
                    Checked::Moved => return Ok(moved()),
                    Checked::LockHeld(n) => {
                        return Ok(Outcome::Skipped(format!("{LOCK_HELD_PREFIX} (skip {n})")));
                    }
                };
            if let Some((root, state)) =
                due::refusal_home(due, tick, settings.every_updates, CODE_DIGEST)
            {
                // One guarded UPDATE of the ended chain's refused columns:
                // still in the state read, the refusal newer than the stored
                // one, and no chain of the key active (another worker's root).
                let state = match state {
                    ChainState::Stopped => "stopped",
                    ChainState::Superseded => "superseded",
                    ChainState::Active => return Err(anyhow!("routing_refusal_home_active")),
                };
                let n = tx.execute(
                    "UPDATE public.math_job_chains SET refused_order_key = $3, refused_source_id = $4, \
                     refused_reason = $5, updated_at = clock_timestamp() \
                     WHERE env = $1 AND root_job_id = $2 AND state = $6 \
                     AND (refused_order_key IS NULL OR refused_order_key < $3) \
                     AND NOT EXISTS (SELECT 1 FROM public.math_job_chains a \
                       WHERE a.env = $1 AND a.zid = $7 AND a.kind = 'routing_weights' \
                       AND a.chain_key = $8 AND a.state = 'active')",
                    &[
                        &settings.env,
                        &root,
                        &tick,
                        &source_id,
                        &reason,
                        &state,
                        &view.zid,
                        &view.chain_key.as_str(),
                    ],
                )?;
                tx.commit()?;
                return Ok(if n == 1 {
                    refused(root)
                } else {
                    Outcome::Skipped("the chain moved since the due query".into())
                });
            }
            let body = manifest(
                settings,
                view,
                rule,
                Value::Null,
                Value::Null,
                json!({"math_tick": tick, "source_id": source_id, "reason": reason}),
                0,
            );
            let req = AdmitRequest {
                zid: view.zid,
                kind: crate::KIND,
                chain_key: &view.chain_key,
                source_id: &source_id,
                order_key: tick,
                code_digest: CODE_DIGEST,
                priority: PRIORITY,
                max_attempts: MAX_ATTEMPTS,
                manifest: &body,
                expected_previous: None,
                inputs: &[],
                refused: Some(RefusedInput {
                    order_key: tick,
                    source_id: &source_id,
                    reason: &reason,
                }),
            };
            Ok(match admit_root(tx, &settings.env, &req)? {
                Some(a) => refused(a.root_job_id),
                None => moved(),
            })
        }
    }
}

/// Explicit-mode admission pass: dispatches `Legacy` (`000060`) to
/// `pass_with_repairs` unchanged and `ComputedHeads` (`000061`) to the
/// `math_routing_heads` protocol (`routing_admit` + `routing_settle` +
/// `pd_job_view`). All failure, backoff, refusal, rearm, and build-handover
/// decisions run purely in Rust.
pub fn pass_with_mode(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    pace: &mut Pace,
    repairs: &mut Repairs,
    mode: store::RoutingSchemaMode,
    runtime: &crate::HeadRuntime,
) -> Result<PassReport> {
    match mode {
        store::RoutingSchemaMode::Legacy => pass_with_repairs(db, pool, settings, pace, repairs),
        store::RoutingSchemaMode::ComputedHeads => {
            pass_heads(db, pool, settings, pace, repairs, runtime)
        }
    }
}

fn manifest_v2(
    settings: &RoutingSettings,
    view: &ChainView,
    rule: &RuleConfig,
    previous: Value,
    capture: Value,
    refused: Value,
    skipped_updates: i64,
) -> Vec<u8> {
    canonical_json(&json!({
        "schema": ADMISSION_SCHEMA_V2,
        "kind": crate::KIND.name(),
        "zid": view.zid,
        "math_env": settings.math_env,
        "chain_key": view.chain_key.as_str(),
        "rule": {"text": rule.to_plain(), "sha256": rule_hex(rule)},
        "capture": capture,
        "refused": refused,
        "previous": previous,
        "skipped_updates": skipped_updates,
        "every_updates": settings.every_updates,
        "code_digest": CODE_DIGEST,
        "storage_agree": StorageConvention::CURRENT.agree,
    }))
}

fn source_limits_digest(
    max_capture_bytes: i32,
    limits: polis_routing_plan::SourceLimits,
) -> String {
    let bytes = canonical_json(&json!({
        "max_capture_bytes": max_capture_bytes,
        "max_bytes": limits.max_bytes,
        "max_depth": limits.max_depth,
        "max_comments": limits.max_comments,
        "max_groups": limits.max_groups,
        "max_cells": limits.max_cells,
        "max_memberships": limits.max_memberships,
    }));
    polis_queue_adapter::math::sha256_hex(&bytes)
}

fn pass_heads(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    pace: &mut Pace,
    repairs: &mut Repairs,
    runtime: &crate::HeadRuntime,
) -> Result<PassReport> {
    pace.begin_pass();
    repairs.observed = None;
    let mut report = PassReport::default();
    let chains = settings.chains();
    if chains.is_empty() {
        return Ok(report);
    }

    let limits_digest = source_limits_digest(settings.max_capture_bytes, settings.source_limits);

    // Continuation pass: finish deferred repairs from prior survey FIRST.
    let mut work: Vec<due::HeadChainView> = if repairs.pending.is_empty() {
        let survey_started = Instant::now();
        let views = match pool
            .session(Session::Due)
            .and_then(|read| due::read_head_chains(read, settings, &chains))
        {
            Ok(v) => v,
            Err(e) => {
                if let Some(theirs) = of_the_database(&e) {
                    report.database = Some(theirs);
                    return Ok(report);
                }
                return Err(e);
            }
        };
        let _ = pace.after(survey_started.elapsed());

        // Inspect unresolved dead tails together on the executor connection
        // (matching discover() so deferred repairs and unavailable signals are
        // tracked identically across passes!).
        let unresolved_jobs: Vec<Uuid> = views
            .iter()
            .filter_map(|hv| unresolved_tail(&hv.view).map(|(_, t)| t.job_id))
            .collect();
        let errors = if unresolved_jobs.is_empty() {
            HashMap::new()
        } else {
            let disp_started = Instant::now();
            let res = queue_dispositions(db, &settings.env, &unresolved_jobs);
            let _ = pace.after(disp_started.elapsed());
            match res {
                Ok(e) => e,
                Err(e) => {
                    if let Some(theirs) = of_the_database(&e) {
                        report.database = Some(theirs);
                        return Ok(report);
                    }
                    return Err(e);
                }
            }
        };

        let mut observed = BTreeSet::new();
        let mut normal = Vec::new();
        for hv in views {
            if let Some(chain) = &hv.view.chain
                && chain.missing_dead_tail
            {
                report.unavailable.push((
                    hv.view.zid,
                    hv.view.chain_key.clone(),
                    chain.root_job_id,
                ));
                continue;
            }
            if let Some((chain, tail)) = unresolved_tail(&hv.view) {
                match errors.get(&tail.job_id) {
                    None => {
                        report.unavailable.push((
                            hv.view.zid,
                            hv.view.chain_key.clone(),
                            chain.root_job_id,
                        ));
                        continue;
                    }
                    Some(code) if !recoverable(code) => {
                        observed.insert((
                            hv.view.zid,
                            hv.view.chain_key.clone(),
                            chain.root_job_id,
                        ));
                        repairs.pending.push_back(Due {
                            view: hv.view.clone(),
                            end: None,
                            start: None,
                        });
                        continue;
                    }
                    Some(_) => {}
                }
            }
            normal.push(hv);
        }
        repairs.observed = Some(observed);
        normal
    } else {
        Vec::new()
    };

    let mut work_iter = work.drain(..);
    while !pace.pass_is_over() {
        let next_hv = if let Some(d) = repairs.pending.pop_front() {
            let about = about(d.view.zid, &d.view.chain_key);
            if pace.is_aside(&about) {
                continue;
            }
            let fresh = due::read_head_chains(db, settings, &[(d.view.zid, d.view.chain_key)])?
                .into_iter()
                .next();
            match fresh {
                Some(hv) => hv,
                None => continue,
            }
        } else if let Some(hv) = work_iter.next() {
            hv
        } else {
            break;
        };

        let about = about(next_hv.view.zid, &next_hv.view.chain_key);
        if pace.is_aside(&about) {
            continue;
        }
        let started = Instant::now();
        let res = act_head(
            db,
            pool,
            settings,
            &next_hv,
            runtime,
            &limits_digest,
            &mut report,
        );
        let go_on = pace.after(started.elapsed());
        match res {
            Ok(Some(acted)) => {
                pace.is_well(&about);
                let slow = matches!(&acted.outcome, Outcome::Refused(r) if r.timed_out());
                report.acted.push(acted);
                if slow {
                    report.database = Some(format!("SQLSTATE {TIMED_OUT}"));
                    break;
                }
            }
            Ok(None) => {
                pace.is_well(&about);
            }
            Err(e) => {
                let why = described(&e);
                pace.set_aside(about, why.clone());
                if let Some(theirs) = of_the_database(&e) {
                    report.database = Some(theirs);
                    break;
                }
                report
                    .failed
                    .push((next_hv.view.zid, next_hv.view.chain_key.clone(), why));
            }
        }
        if !go_on {
            break;
        }
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn act_head(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    hv: &due::HeadChainView,
    runtime: &crate::HeadRuntime,
    limits_digest: &str,
    report: &mut PassReport,
) -> Result<Option<Acted>> {
    let view = &hv.view;
    let zid = view.zid;
    let ck = &view.chain_key;
    let acted = |ended: Option<End>, outcome: Outcome| {
        Some(Acted {
            zid,
            chain_key: ck.clone(),
            ended,
            outcome,
        })
    };

    // 1. Check build rank & digest fence FIRST (even if no math row yet).
    let head_rank = hv.head.as_ref().map_or(0, |h| h.build_rank);
    let head_digest = hv.head.as_ref().and_then(|h| h.build_digest.as_deref());
    let fence =
        crate::policy::check_build_fence(head_rank, head_digest, runtime.build_rank, CODE_DIGEST);
    match fence {
        crate::policy::BuildFenceStatus::LowerRankFenced => return Ok(None),
        crate::policy::BuildFenceStatus::SameRankDigestConflict => {
            return Err(anyhow!(
                "routing_same_rank_digest_conflict: head rank {} pinned to {} but worker digest is {}",
                head_rank,
                head_digest.unwrap_or("none"),
                CODE_DIGEST
            ));
        }
        crate::policy::BuildFenceStatus::Unclaimed
        | crate::policy::BuildFenceStatus::SameBuild
        | crate::policy::BuildFenceStatus::HigherRank => {}
    }

    // 2. Reconcile any unsettled dead/cancelled tail on an active chain or a
    //    stopped chain missing its winning terminal failure reason using
    //    existing `pd_job_view` + `routing_settle` BEFORE deciding new work.
    if let Some(chain) = &view.chain {
        if chain.missing_dead_tail {
            report
                .unavailable
                .push((zid, ck.clone(), chain.root_job_id));
            return Ok(None);
        }
        if let Some(tail) = &chain.tail {
            let needs_active_settle = chain.state == ChainState::Active
                && matches!(tail.state.as_deref(), Some("dead" | "cancelled"));
            let needs_stopped_reason = chain.state == ChainState::Stopped
                && chain.last_failure_reason.is_none()
                && tail.state.as_deref() == Some("dead");
            if needs_active_settle || needs_stopped_reason {
                let Some(head) = &hv.head else {
                    return Ok(None);
                };
                let Some(obs) = store::observe_job_via_pd_view(db, &settings.env, tail.job_id)?
                else {
                    report
                        .unavailable
                        .push((zid, ck.clone(), chain.root_job_id));
                    return Ok(None);
                };
                let code = match obs.error_code.as_deref() {
                    Some(c) => c,
                    None if obs.state == "cancelled" => "cancelled",
                    None => {
                        report
                            .unavailable
                            .push((zid, ck.clone(), chain.root_job_id));
                        return Ok(None);
                    }
                };
                let (target_state, target_state_reason, target_failure_reason) =
                    if obs.state == "cancelled" {
                        ("stopped", format!("job {} is cancelled", tail.job_id), None)
                    } else {
                        match crate::policy::classify_failure(code) {
                            crate::policy::FailureClass::SourceSuperseded => (
                                "superseded",
                                crate::policy::SOURCE_SUPERSEDED.to_owned(),
                                None,
                            ),
                            crate::policy::FailureClass::Lost { record_reason } => (
                                "stopped",
                                format!("job {} is dead: {code}", tail.job_id),
                                record_reason.then(|| code.to_owned()),
                            ),
                            crate::policy::FailureClass::Permanent => (
                                "stopped",
                                format!("job {} is dead: {code}", tail.job_id),
                                Some(code.to_owned()),
                            ),
                        }
                    };
                if !needs_active_settle && target_failure_reason.is_none() {
                    // Already stopped without a permanent failure reason (e.g. lease_expired).
                } else {
                    let mut tx = db
                        .build_transaction()
                        .isolation_level(IsolationLevel::ReadCommitted)
                        .start()?;
                    tx.batch_execute(store::BOUNDS)?;
                    let chain_state_str = match chain.state {
                        ChainState::Active => "active",
                        ChainState::Stopped => "stopped",
                        ChainState::Superseded => "superseded",
                    };
                    let reply = store::call_routing_settle(
                        &mut tx,
                        &store::RoutingSettleParams {
                            env: &settings.env,
                            zid,
                            chain_key: ck.as_str(),
                            expected_revision: head.revision,
                            build_rank: runtime.build_rank,
                            build_digest: CODE_DIGEST,
                            action: "settle_chain",
                            root_job_id: Some(chain.root_job_id),
                            job_id: Some(tail.job_id),
                            expected_chain_state: Some(chain_state_str),
                            expected_chain_failure: chain.last_failure_reason.as_deref(),
                            expected_job_state: Some(&obs.state),
                            expected_job_version: Some(obs.version),
                            expected_mgmt_version: Some(obs.mgmt_version),
                            expected_attempt_id: obs.attempt_id,
                            expected_error_code: obs.error_code.as_deref(),
                            expected_has_attempts: Some(obs.has_attempts),
                            owner: None,
                            attempt: None,
                            lease_epoch: None,
                            end_action: None,
                            end_error: None,
                            target_chain_state: Some(target_state),
                            target_state_reason: Some(&target_state_reason),
                            target_failure_reason: target_failure_reason.as_deref(),
                            advance_fence: false,
                        },
                    )?;
                    if reply["outcome"] == "ok" {
                        tx.commit()?;
                        // Re-read fresh view next pass (or immediately) so settled state drives decision.
                        let fresh = due::read_head_chains(db, settings, &[(zid, ck.clone())])?
                            .into_iter()
                            .next();
                        if let Some(fresh_hv) = fresh {
                            return act_head(
                                db,
                                pool,
                                settings,
                                &fresh_hv,
                                runtime,
                                limits_digest,
                                report,
                            );
                        }
                        return Ok(None);
                    } else {
                        tx.rollback()?;
                        return Ok(None);
                    }
                }
            }
        }
    }

    // 3. Higher-rank upgrade handover over in-flight work on an active chain:
    //    - NEVER steal a running/attempted lease (wait until it finishes or expires & is reaped).
    //    - Cancel an UNSTARTED queued/retry_wait job (0 attempts) atomically and advance fence!
    if let Some(chain) = &view.chain
        && chain.state == ChainState::Active
        && let Some(tail) = &chain.tail
        && matches!(
            tail.state.as_deref(),
            Some("queued" | "retry_wait" | "running" | "parked")
        )
    {
        if fence == crate::policy::BuildFenceStatus::HigherRank
            && matches!(tail.state.as_deref(), Some("queued" | "retry_wait"))
            && let Some(head) = &hv.head
            && let Some(obs) = store::observe_job_via_pd_view(db, &settings.env, tail.job_id)?
            && !obs.has_attempts
        {
            let mut tx = db
                .build_transaction()
                .isolation_level(IsolationLevel::ReadCommitted)
                .start()?;
            tx.batch_execute(store::BOUNDS)?;
            let reply = store::call_routing_settle(
                &mut tx,
                &store::RoutingSettleParams {
                    env: &settings.env,
                    zid,
                    chain_key: ck.as_str(),
                    expected_revision: head.revision,
                    build_rank: runtime.build_rank,
                    build_digest: CODE_DIGEST,
                    action: "cancel_unstarted_and_supersede",
                    root_job_id: Some(chain.root_job_id),
                    job_id: Some(tail.job_id),
                    expected_chain_state: Some("active"),
                    expected_chain_failure: chain.last_failure_reason.as_deref(),
                    expected_job_state: Some(&obs.state),
                    expected_job_version: Some(obs.version),
                    expected_mgmt_version: Some(obs.mgmt_version),
                    expected_attempt_id: obs.attempt_id,
                    expected_error_code: obs.error_code.as_deref(),
                    expected_has_attempts: Some(false),
                    owner: None,
                    attempt: None,
                    lease_epoch: None,
                    end_action: None,
                    end_error: None,
                    target_chain_state: Some("superseded"),
                    target_state_reason: Some("replaced_by_higher_rank_build"),
                    target_failure_reason: None,
                    advance_fence: true,
                },
            )?;
            if reply["outcome"] == "ok" {
                tx.commit()?;
                let fresh = due::read_head_chains(db, settings, &[(zid, ck.clone())])?
                    .into_iter()
                    .next();
                if let Some(fresh_hv) = fresh {
                    return act_head(
                        db,
                        pool,
                        settings,
                        &fresh_hv,
                        runtime,
                        limits_digest,
                        report,
                    );
                }
            } else {
                tx.rollback()?;
            }
        }
        // In-flight work still owns this scope; never admit a second concurrent job.
        return Ok(None);
    }

    // 4. Permanent terminal stop stays stopped across ticks, restarts, and new builds
    //    until an explicit operator rearm supersedes the stopped root.
    if let Some(chain) = &view.chain
        && chain.state == ChainState::Stopped
        && crate::policy::is_permanent_failure_reason(chain.last_failure_reason.as_deref())
    {
        return Ok(None);
    }

    // 5. Check live source metadata (NULL-preserving; no row or tick < 0 -> no work).
    let Some(tick) = view.math_tick else {
        return Ok(None);
    };
    if tick < 0 {
        return Ok(None);
    }
    let live_source = crate::policy::SourceTuple {
        tick,
        modified: view.modified,
        vote_ts: hv.last_vote_timestamp,
    };

    // 6. Check whether explicit operator rearm or source-superseded retry applies.
    let explicitly_rearmed = view.chain.as_ref().is_some_and(|c| {
        c.state == ChainState::Superseded
            && hv.chain_state_reason.as_deref() == Some(crate::policy::OPERATOR_REARM_REASON)
    });
    let after_source_superseded = view.chain.as_ref().is_some_and(|c| {
        c.state == ChainState::Superseded
            && matches!(
                hv.chain_state_reason.as_deref(),
                Some(crate::policy::SOURCE_SUPERSEDED | "replaced_by_higher_rank_build")
            )
    });

    // 7. Determine whether a new job is due AND exact transition (continue vs new_root).
    let k = i64::from(settings.every_updates.max(1));
    let mut after_lost_again: Option<String> = None;
    let mut is_continue_chain = false;
    let mut end_active_state: Option<(&str, String)> = None;

    let mut code_changed_flag = false;
    let mut legacy_v2_flag = false;

    if let Some(chain) = &view.chain {
        // Check over_limit capture refusal BEFORE opening math_main.data!
        let has_over_limit_refusal = hv.refused_source_id.as_deref().is_some_and(|raw| {
            crate::policy::decode_refusal_source_id(raw).is_some_and(|d| d.kind == "over_limit")
        });
        if !explicitly_rearmed
            && !after_source_superseded
            && crate::policy::should_skip_over_limit_refusal(
                &runtime.policy,
                hv.refused_source_id.as_deref(),
                live_source,
                limits_digest,
                hv.chain_age_secs,
            )
        {
            return Ok(None);
        }
        // When an over_limit refusal is eligible for recheck (limit raised or
        // changed generation past the recheck interval), that eligibility is
        // an INDEPENDENT reason to capture even if refused_tick == current_tick!
        let refusal_recheck_due = has_over_limit_refusal;

        // Check same-tick changed metadata or once-only legacy /1 manifest upgrade!
        let tail_source_matches = chain.tail.as_ref().is_some_and(|t| {
            t.tick == live_source.tick
                && hv.tail_manifest_schema.as_deref() == Some(ADMISSION_SCHEMA_V2)
                && hv.tail_has_manifest_modified
                && hv.tail_manifest_modified == live_source.modified
                && hv.tail_manifest_vote_ts == live_source.vote_ts
        });
        let legacy_manifest_needs_v2 = chain.state == ChainState::Active
            && chain.tail.as_ref().is_some_and(|t| {
                t.state.as_deref() == Some("succeeded")
                    && hv.tail_manifest_schema.as_deref() == Some(ADMISSION_SCHEMA_V1)
            });
        legacy_v2_flag = legacy_manifest_needs_v2;
        let base = match (chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let newest_code = chain.newest_code_digest.as_deref();
        let code_changed = newest_code.is_some_and(|c| c != CODE_DIGEST);

        let tail_succeeded_at_tick = chain
            .tail
            .as_ref()
            .is_some_and(|t| t.tick == tick && t.state.as_deref() == Some("succeeded"));
        let tick_moved = match base {
            None => true,
            Some(b) => {
                tick < b
                    || tick >= b.saturating_add(k)
                    || (tick == b
                        && tail_succeeded_at_tick
                        && !tail_source_matches
                        && !legacy_manifest_needs_v2
                        && chain.refused_order_key != Some(tick))
            }
        };

        // Check bounded lost-job retry when tick did not move!
        let lost_again =
            if !tick_moved && !code_changed && !explicitly_rearmed && !after_source_superseded {
                let dummy_due = due::Due {
                    view: view.clone(),
                    end: None,
                    start: Some(due::Start::Root),
                };
                due::again(&dummy_due, tick, settings.every_updates, CODE_DIGEST)
            } else {
                None
            };

        if let Some(ref ag) = lost_again {
            // Derive prior repeat count from `;again:b1,b2` on the dead tail,
            // and skip BEFORE opening math_main.data while in transient backoff!
            let prior_repeats = chain
                .tail
                .as_ref()
                .and_then(|t| due::split_again(&t.source_id))
                .map_or(0, |(_, builds)| builds.len());
            if crate::policy::lost_job_backoff_remaining(
                &runtime.policy,
                prior_repeats,
                hv.tail_age_secs,
            )
            .is_some()
            {
                return Ok(None);
            }
            let _ = ag;
        }

        code_changed_flag = code_changed;
        let work_needed = explicitly_rearmed
            || after_source_superseded
            || refusal_recheck_due
            || tick_moved
            || code_changed
            || legacy_manifest_needs_v2
            || lost_again.is_some();

        if !work_needed {
            // Rank bump alone with same code digest & unchanged input advances
            // the durable fence without requiring a redundant second result!
            if (fence == crate::policy::BuildFenceStatus::HigherRank
                || fence == crate::policy::BuildFenceStatus::Unclaimed)
                && let Some(head) = &hv.head
                && (head.build_rank == 0 || runtime.build_rank > head.build_rank)
                && !code_changed
            {
                let mut tx = db
                    .build_transaction()
                    .isolation_level(IsolationLevel::ReadCommitted)
                    .start()?;
                tx.batch_execute(store::BOUNDS)?;
                let reply = store::call_routing_settle(
                    &mut tx,
                    &store::RoutingSettleParams {
                        env: &settings.env,
                        zid,
                        chain_key: ck.as_str(),
                        expected_revision: head.revision,
                        build_rank: runtime.build_rank,
                        build_digest: CODE_DIGEST,
                        action: "advance_fence",
                        root_job_id: None,
                        job_id: None,
                        expected_chain_state: None,
                        expected_chain_failure: None,
                        expected_job_state: None,
                        expected_job_version: None,
                        expected_mgmt_version: None,
                        expected_attempt_id: None,
                        expected_error_code: None,
                        expected_has_attempts: None,
                        owner: None,
                        attempt: None,
                        lease_epoch: None,
                        end_action: None,
                        end_error: None,
                        target_chain_state: None,
                        target_state_reason: None,
                        target_failure_reason: None,
                        advance_fence: true,
                    },
                )?;
                if reply["outcome"] == "ok" {
                    tx.commit()?;
                } else {
                    tx.rollback()?;
                }
            }
            return Ok(None);
        }

        after_lost_again = lost_again;

        // Rust chooses exact chain transition (`continue_chain` vs `new_root`).
        if chain.state == ChainState::Active {
            let can_continue = chain.tail.as_ref().is_some_and(|t| {
                t.state.as_deref() == Some("succeeded")
                    && t.output_sha256.is_some()
                    && tick > t.tick
                    && chain.refused_order_key.is_none_or(|r| tick > r)
                    && !code_changed
                    && after_lost_again.is_none()
            });
            if can_continue {
                is_continue_chain = true;
            } else {
                let reason = if code_changed {
                    format!("build changed to {CODE_DIGEST}")
                } else if base.is_some_and(|b| tick < b) {
                    format!("math_tick reset to {tick}")
                } else if legacy_manifest_needs_v2 {
                    "upgrading_manifest_v2".to_owned()
                } else {
                    format!("restarting at math_tick {tick}")
                };
                end_active_state = Some(("superseded", reason));
            }
        }
    }

    // 8. Capture math_main.data ONCE on the read pool and release connection.
    let rule = *settings
        .rule_of(zid, ck)
        .ok_or_else(|| anyhow!("routing_rule_missing {}", ck.as_str()))?;
    let cap_session = pool.session(Session::Capture)?;
    let captured = RoutingCapture::read(
        cap_session,
        zid,
        &settings.math_env,
        settings.max_capture_bytes,
    );
    let capture = match captured {
        Ok(c) => c,
        Err(CaptureError::Absent | CaptureError::Uncommitted { .. }) => {
            return Ok(None);
        }
        Err(CaptureError::TooLarge {
            bytes,
            limit,
            math_tick,
        }) => {
            let ref_src = crate::policy::encode_refusal_source_id(
                crate::policy::SourceTuple {
                    tick: math_tick,
                    modified: view.modified,
                    vote_ts: hv.last_vote_timestamp,
                },
                limits_digest,
                "over_limit",
            );
            let reason = format!("routing_capture_too_large: {bytes} bytes, limit {limit}");
            return record_head_refusal(
                db,
                settings,
                hv,
                runtime,
                &rule,
                math_tick,
                &ref_src,
                &reason,
                end_active_state,
            )
            .map(|o| acted(None, o));
        }
        Err(CaptureError::Shape { field, math_tick }) => {
            let ref_src = crate::policy::encode_refusal_source_id(
                crate::policy::SourceTuple {
                    tick: math_tick,
                    modified: view.modified,
                    vote_ts: hv.last_vote_timestamp,
                },
                limits_digest,
                "refused",
            );
            let reason = format!("routing_capture_shape: {field}");
            return record_head_refusal(
                db,
                settings,
                hv,
                runtime,
                &rule,
                math_tick,
                &ref_src,
                &reason,
                end_active_state,
            )
            .map(|o| acted(None, o));
        }
        Err(CaptureError::Database(e)) => {
            if e.code().is_some_and(|c| c.code() == TIMED_OUT) {
                let ref_src =
                    crate::policy::encode_refusal_source_id(live_source, limits_digest, "refused");
                let reason = format!("routing_capture_database: SQLSTATE {TIMED_OUT}");
                return record_head_refusal(
                    db,
                    settings,
                    hv,
                    runtime,
                    &rule,
                    live_source.tick,
                    &ref_src,
                    &reason,
                    end_active_state,
                )
                .map(|o| acted(None, o));
            }
            return Err(e.into());
        }
    };

    let stored = capture.canonical_bytes();
    let capture_digest = polis_queue_adapter::math::sha256_hex(&stored);
    if let Err(refused_err) = decode::frames(&capture, &rule, &settings.source_limits) {
        let ref_src = crate::policy::encode_refusal_source_id(
            crate::policy::SourceTuple {
                tick: capture.math_tick(),
                modified: capture.modified(),
                vote_ts: Some(capture.t()),
            },
            limits_digest,
            "refused",
        );
        let reason = format!("routing_capture_refused: {refused_err:?}");
        return record_head_refusal(
            db,
            settings,
            hv,
            runtime,
            &rule,
            capture.math_tick(),
            &ref_src,
            &reason,
            end_active_state,
        )
        .map(|o| acted(None, o));
    }

    // Recheck the captured source tuple BEFORE applying the chain transition:
    // if math_main reset or changed between discovery and capture, recompute
    // continue_chain vs new_root strictly from cap_tick / cap_source so a
    // continuation decision from a higher tick can NEVER be carried across a reset!
    let cap_tick = capture.math_tick();
    let cap_source = crate::policy::SourceTuple {
        tick: cap_tick,
        modified: capture.modified(),
        vote_ts: Some(capture.t()),
    };
    if let Some(chain) = &view.chain
        && chain.state == ChainState::Active
    {
        let cap_base = match (chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let can_continue_cap = chain.tail.as_ref().is_some_and(|t| {
            t.state.as_deref() == Some("succeeded")
                && t.output_sha256.is_some()
                && cap_tick > t.tick
                && chain.refused_order_key.is_none_or(|r| cap_tick > r)
                && !code_changed_flag
                && !legacy_v2_flag
                && after_lost_again.is_none()
        });
        if can_continue_cap {
            is_continue_chain = true;
            end_active_state = None;
        } else {
            is_continue_chain = false;
            let reason = if code_changed_flag {
                format!("build changed to {CODE_DIGEST}")
            } else if cap_base.is_some_and(|b| cap_tick < b) {
                format!("math_tick reset to {cap_tick}")
            } else if legacy_v2_flag {
                "upgrading_manifest_v2".to_owned()
            } else {
                format!("restarting at math_tick {cap_tick}")
            };
            end_active_state = Some(("superseded", reason));
        }
    }
    let (prev_val, manifest_prev, prev_out_sha, skipped) = if is_continue_chain {
        let tail = view
            .chain
            .as_ref()
            .and_then(|c| c.tail.as_ref())
            .ok_or_else(|| anyhow!("missing tail for continue_chain"))?;
        let psha = tail
            .output_sha256
            .as_deref()
            .ok_or_else(|| anyhow!("missing output_sha256 for continue_chain"))?;
        (
            json!({
                "job_id": tail.job_id.to_string(),
                "output_sha256": psha,
                "math_tick": tail.tick,
            }),
            Some(tail.job_id),
            Some(psha.to_owned()),
            (cap_tick - tail.tick - 1).max(0),
        )
    } else {
        (Value::Null, None, None, 0)
    };

    let after_a_lost_job = after_lost_again.is_some();
    let source_id = format!(
        "tick:{cap_tick};capture:{capture_digest}{}",
        after_lost_again.unwrap_or_default()
    );
    let manifest_bytes = manifest_v2(
        settings,
        view,
        &rule,
        prev_val,
        json!({
            "sha256": capture_digest,
            "schema": ROUTING_CAPTURE_SCHEMA,
            "math_tick": cap_tick,
            "modified": capture.modified(),
            "t": capture.t(),
        }),
        Value::Null,
        skipped,
    );
    let manifest_digest = polis_queue_adapter::math::sha256_hex(&manifest_bytes);
    let inputs_slice: [&[u8]; 1] = [&stored];
    let req = AdmitRequest {
        zid,
        kind: crate::KIND,
        chain_key: ck,
        source_id: &source_id,
        order_key: cap_tick,
        code_digest: CODE_DIGEST,
        priority: PRIORITY,
        max_attempts: MAX_ATTEMPTS,
        manifest: &manifest_bytes,
        expected_previous: manifest_prev,
        inputs: &inputs_slice,
        refused: None,
    };
    let frame = store::AdmissionFrame::of(&req);
    let frame_bytes = serde_json::to_vec(&frame)?;
    let frame_json = serde_json::to_value(&frame)?;
    let frame_digest = polis_queue_adapter::math::sha256_hex(&frame_bytes);
    let job_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();

    let exp_chain_state = view.chain.as_ref().map(|c| match c.state {
        ChainState::Active => "active",
        ChainState::Stopped => "stopped",
        ChainState::Superseded => "superseded",
    });
    let exp_tail = view.chain.as_ref().and_then(|c| c.tail.as_ref());
    let exp_prev_sha = exp_tail.and_then(|t| t.output_sha256.as_deref());

    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(store::BOUNDS)?;
    store::put_input(&mut tx, &settings.env, zid, &stored)?;
    store::put_input(&mut tx, &settings.env, zid, &manifest_bytes)?;
    store::put_input(&mut tx, &settings.env, zid, &frame_bytes)?;

    let action_str = if is_continue_chain {
        "continue_chain"
    } else {
        "new_root"
    };
    let reply = store::call_routing_admit(
        &mut tx,
        &store::RoutingAdmitParams {
            env: &settings.env,
            zid,
            chain_key: ck.as_str(),
            math_env: &settings.math_env,
            expected_revision: hv.head.as_ref().map(|h| h.revision),
            build_rank: runtime.build_rank,
            build_digest: CODE_DIGEST,
            expected_root_job_id: view.chain.as_ref().map(|c| c.root_job_id),
            expected_chain_state: exp_chain_state,
            expected_tail_job_id: exp_tail.map(|t| t.job_id),
            expected_tail_state: exp_tail.and_then(|t| t.state.as_deref()),
            expected_prev_output_sha: exp_prev_sha,
            expected_source: cap_source,
            action: action_str,
            end_state: end_active_state.as_ref().map(|(s, _)| *s),
            end_reason: end_active_state.as_ref().map(|(_, r)| r.as_str()),
            refused_order_key: None,
            refused_source_id: None,
            refused_reason: None,
            job_id: Some(job_id),
            run_id: Some(run_id),
            source_id: Some(&source_id),
            priority: Some(PRIORITY),
            max_attempts: Some(MAX_ATTEMPTS),
            manifest_sha: Some(&manifest_digest),
            frame_sha: Some(&frame_digest),
            frame_json: Some(&frame_json),
        },
    )?;

    let _ = prev_out_sha;
    match reply["outcome"].as_str() {
        Some("ok") => {
            tx.commit()?;
            let root_job_id = Uuid::parse_str(
                reply["root_job_id"]
                    .as_str()
                    .ok_or_else(|| anyhow!("routing_admit missing root_job_id"))?,
            )?;
            let previous_job_id = reply["previous_job_id"]
                .as_str()
                .map(Uuid::parse_str)
                .transpose()?;
            Ok(acted(
                None,
                Outcome::Admitted(Admitted {
                    zid,
                    chain_key: ck.clone(),
                    job_id,
                    root_job_id,
                    previous_job_id,
                    math_tick: cap_tick,
                    source_id,
                    capture_digest,
                    manifest_digest,
                    skipped_updates: skipped,
                    after_a_lost_job,
                    new: true,
                }),
            ))
        }
        other => {
            tx.rollback()?;
            Ok(acted(
                None,
                Outcome::Skipped(other.unwrap_or("skipped").to_owned()),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_head_refusal(
    db: &mut Client,
    settings: &RoutingSettings,
    hv: &due::HeadChainView,
    runtime: &crate::HeadRuntime,
    rule: &RuleConfig,
    tick: i64,
    refused_source_id: &str,
    reason: &str,
    end_active_state: Option<(&str, String)>,
) -> Result<Outcome> {
    let view = &hv.view;
    let zid = view.zid;
    let ck = &view.chain_key;
    let exp_chain_state = view.chain.as_ref().map(|c| match c.state {
        ChainState::Active => "active",
        ChainState::Stopped => "stopped",
        ChainState::Superseded => "superseded",
    });
    let exp_tail = view.chain.as_ref().and_then(|c| c.tail.as_ref());
    let exp_prev_sha = exp_tail.and_then(|t| t.output_sha256.as_deref());
    let expected_source = crate::policy::SourceTuple {
        tick,
        modified: view.modified,
        vote_ts: hv.last_vote_timestamp,
    };

    // Record on existing chain when one exists and is not being superseded;
    // otherwise create a refused root with its unstarted job cancelled atomically.
    let on_existing = view.chain.is_some() && end_active_state.is_none();

    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(store::BOUNDS)?;

    let reply = if on_existing {
        store::call_routing_admit(
            &mut tx,
            &store::RoutingAdmitParams {
                env: &settings.env,
                zid,
                chain_key: ck.as_str(),
                math_env: &settings.math_env,
                expected_revision: hv.head.as_ref().map(|h| h.revision),
                build_rank: runtime.build_rank,
                build_digest: CODE_DIGEST,
                expected_root_job_id: view.chain.as_ref().map(|c| c.root_job_id),
                expected_chain_state: exp_chain_state,
                expected_tail_job_id: exp_tail.map(|t| t.job_id),
                expected_tail_state: exp_tail.and_then(|t| t.state.as_deref()),
                expected_prev_output_sha: exp_prev_sha,
                expected_source,
                action: "record_refusal_on_chain",
                end_state: None,
                end_reason: None,
                refused_order_key: Some(tick),
                refused_source_id: Some(refused_source_id),
                refused_reason: Some(reason),
                job_id: None,
                run_id: None,
                source_id: None,
                priority: None,
                max_attempts: None,
                manifest_sha: None,
                frame_sha: None,
                frame_json: None,
            },
        )?
    } else {
        let manifest_bytes = manifest_v2(
            settings,
            view,
            rule,
            Value::Null,
            Value::Null,
            json!({"math_tick": tick, "source_id": refused_source_id, "reason": reason}),
            0,
        );
        let manifest_digest = polis_queue_adapter::math::sha256_hex(&manifest_bytes);
        let req = AdmitRequest {
            zid,
            kind: crate::KIND,
            chain_key: ck,
            source_id: refused_source_id,
            order_key: tick,
            code_digest: CODE_DIGEST,
            priority: PRIORITY,
            max_attempts: MAX_ATTEMPTS,
            manifest: &manifest_bytes,
            expected_previous: None,
            inputs: &[],
            refused: Some(store::RefusedInput {
                order_key: tick,
                source_id: refused_source_id,
                reason,
            }),
        };
        let frame = store::AdmissionFrame::of(&req);
        let frame_bytes = serde_json::to_vec(&frame)?;
        let frame_json = serde_json::to_value(&frame)?;
        let frame_digest = polis_queue_adapter::math::sha256_hex(&frame_bytes);
        let job_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        store::put_input(&mut tx, &settings.env, zid, &manifest_bytes)?;
        store::put_input(&mut tx, &settings.env, zid, &frame_bytes)?;
        store::call_routing_admit(
            &mut tx,
            &store::RoutingAdmitParams {
                env: &settings.env,
                zid,
                chain_key: ck.as_str(),
                math_env: &settings.math_env,
                expected_revision: hv.head.as_ref().map(|h| h.revision),
                build_rank: runtime.build_rank,
                build_digest: CODE_DIGEST,
                expected_root_job_id: view.chain.as_ref().map(|c| c.root_job_id),
                expected_chain_state: exp_chain_state,
                expected_tail_job_id: exp_tail.map(|t| t.job_id),
                expected_tail_state: exp_tail.and_then(|t| t.state.as_deref()),
                expected_prev_output_sha: exp_prev_sha,
                expected_source,
                action: "record_refusal_new_root",
                end_state: end_active_state.as_ref().map(|(s, _)| *s),
                end_reason: end_active_state.as_ref().map(|(_, r)| r.as_str()),
                refused_order_key: Some(tick),
                refused_source_id: Some(refused_source_id),
                refused_reason: Some(reason),
                job_id: Some(job_id),
                run_id: Some(run_id),
                source_id: Some(refused_source_id),
                priority: Some(PRIORITY),
                max_attempts: Some(MAX_ATTEMPTS),
                manifest_sha: Some(&manifest_digest),
                frame_sha: Some(&frame_digest),
                frame_json: Some(&frame_json),
            },
        )?
    };

    if reply["outcome"] == "ok" {
        tx.commit()?;
        let root_job_id = Uuid::parse_str(
            reply["root_job_id"]
                .as_str()
                .ok_or_else(|| anyhow!("refusal missing root_job_id"))?,
        )?;
        Ok(Outcome::Refused(Refused {
            zid,
            chain_key: ck.clone(),
            math_tick: tick,
            source_id: refused_source_id.to_owned(),
            reason: reason.to_owned(),
            root_job_id,
        }))
    } else {
        tx.rollback()?;
        Ok(Outcome::Skipped(
            reply["outcome"].as_str().unwrap_or("skipped").to_owned(),
        ))
    }
}
