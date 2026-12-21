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
use crate::capture::{
    self, AvailabilityCounts, CaptureError, ROUTING_CAPTURE_SCHEMA, RoutingCapture,
};
use crate::decode;
use crate::due::{self, ChainView, Decision, Due, End, Start};
use crate::read_pool::{ReadPool, Session};
use crate::settings::{RoutingSettings, ScoreSettings, rule_hex};
use crate::step::RuleRef;
use crate::{CODE_DIGEST, KIND};
use anyhow::{Result, anyhow};
use polis_pca_kmeans::votes::StorageConvention;
use polis_queue_adapter::jobs::math::admission::{Contention, LOCK_HELD_PREFIX};
use polis_queue_adapter::jobs::math::pace::Pace;
use polis_queue_adapter::jobs::math::store::{
    self, Admit, AdmitRequest, ChainKey, ChainState, RefusedInput,
};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::{
    TIMED_OUT, described, of_the_database, of_the_document, sql_state,
};
use postgres::{Client, GenericClient, IsolationLevel, Transaction};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The schema of the admission manifest of a routing weights job.
pub const ADMISSION_SCHEMA: &str = "polis-math.routing-admission/1";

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
    /// Reset-safe cross-root result order allocated under the admission lock.
    pub order_key: i64,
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
    pub availability: AvailabilityCounts,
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
    pass_with_repairs(
        db,
        pool,
        &settings.clone().into(),
        pace,
        &mut Repairs::default(),
    )
}

/// Run the same due query, scheduling and admission for both capture versions.
pub fn score_pass(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &ScoreSettings,
) -> Result<PassReport> {
    pass_with_repairs(
        db,
        pool,
        settings,
        &mut Pace::none(),
        &mut Repairs::default(),
    )
}

#[derive(Default)]
pub(crate) struct Repairs {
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
    settings: &ScoreSettings,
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
        let acted = act_score(
            db,
            pool,
            settings,
            &d,
            &mut repairs.contention,
            &mut report.availability,
        );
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
    settings: &ScoreSettings,
    pace: &mut Pace,
    repairs: &mut Repairs,
    report: &mut PassReport,
) -> Result<Vec<Due>> {
    let started = Instant::now();
    // One statement for the whole list; a list that cannot be read is asked
    // for again by the next pass, after the loop's longer wait.
    let views = pool
        .session(Session::Due)
        .and_then(|read| due::read_chains(read, settings, &settings.chains()));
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
    act_score(
        db,
        pool,
        &settings.clone().into(),
        due,
        contention,
        &mut AvailabilityCounts::default(),
    )
}

fn act_score(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &ScoreSettings,
    due: &Due,
    contention: &mut Contention,
    counts: &mut AvailabilityCounts,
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
    if let Some(pair) = settings
        .pairs
        .iter()
        .find(|p| settings.pair_key(view.zid, p) == view.chain_key)
    {
        let text = pair.to_plain();
        let named = RuleRef {
            sha256: polis_queue_adapter::math::sha256_hex(text.as_bytes()),
            text,
        };
        let tick = view
            .math_tick
            .ok_or_else(|| anyhow!("routing_missing_tick"))?;
        // Shed vectors on the first fresh admission after a lost read.
        // All permanent stops and the existing due cadence still apply.
        let failed = view
            .chain
            .as_ref()
            .and_then(|c| c.last_failure_reason.as_deref())
            == Some(capture::EMBEDDING_FAILURE);
        let input = capture::paired(pool, settings, view.zid, tick, pair, failed, counts).and_then(
            |bytes| {
                let frames = decode::pair_frames(&bytes, pair, &settings.source_limits)?;
                anyhow::ensure!(
                    frames.zid == view.zid
                        && frames.math_env == settings.math_env
                        && frames.math_tick >= tick,
                    "routing_pair_identity"
                );
                Ok((frames.math_tick, frames.t, bytes))
            },
        );
        let outcome = match input {
            Ok((actual, t, bytes)) if still_due(due, actual, settings) => admit(
                db,
                settings,
                due,
                start,
                (actual, t, capture::PAIR_SCHEMA),
                &bytes,
                &named,
                contention,
                &mut lock_wait,
            )?,
            Ok((actual, _, _)) => Outcome::Skipped(no_newer(actual)),
            Err(error) => {
                counts.add("core_failure", 1);
                // Never propagate raw input or server error details.
                let (source, reason) = if let Some(e) = error
                    .downcast_ref::<postgres::Error>()
                    .filter(|e| of_the_document(e))
                {
                    let code = sql_state(e).unwrap_or("none");
                    (
                        format!("tick:{tick};unread:{code}"),
                        format!("capture_unreadable: SQLSTATE {code}"),
                    )
                } else if of_the_database(&error).is_some() {
                    return Err(error.context("routing_pair_database"));
                } else {
                    (
                        format!("tick:{tick};paired-unavailable"),
                        "capture_refused: paired_input".into(),
                    )
                };
                refuse(
                    db,
                    settings,
                    due,
                    start,
                    tick,
                    &source,
                    &reason,
                    &named,
                    contention,
                    &mut lock_wait,
                )?
            }
        };
        return Ok((acted(ended, outcome), lock_wait));
    }
    let rule = *settings
        .rule_of(view.zid, &view.chain_key)
        .ok_or_else(|| anyhow!("routing_chain_not_listed"))?;
    let named = RuleRef {
        text: rule.to_plain(),
        sha256: rule_hex(&rule),
    };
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
                &named,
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
                &named,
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
                &named,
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
            &named,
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
        (tick, capture.t(), ROUTING_CAPTURE_SCHEMA),
        &stored,
        &named,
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
    code == "lease_expired"
        || due::LOST_REASONS.contains(&code)
        || due::NON_TERMINAL_REASONS.contains(&code)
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
    store::lock_routing_scope(&mut tx, &settings.env, due.view.zid, &due.view.chain_key)?;
    let mut expected = due.view.chain.clone();
    if let Some(chain) = &mut expected {
        if let Some(tail) = &chain.tail {
            store::prune::lock_job(&mut tx, &settings.env, tail.job_id)?;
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

#[allow(clippy::too_many_arguments)]
fn manifest(
    settings: &RoutingSettings,
    view: &ChainView,
    rule: &RuleRef,
    order_key: i64,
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
        "order_key": order_key,
        "rule": rule,
        "capture": capture,
        "refused": refused,
        "previous": previous,
        "skipped_updates": skipped_updates,
        "every_updates": settings.every_updates,
        "code_digest": CODE_DIGEST,
        // The storage convention the capture's update was computed under,
        // named through the convention module.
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
    capture: (i64, i64, &str),
    stored: &[u8],
    rule: &RuleRef,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Outcome> {
    let view = &due.view;
    let (tick, t, schema) = capture;
    // Precompute capture digest, source id, and independent JSON metadata
    // before acquiring any transaction lock.
    let capture_digest = polis_queue_adapter::math::sha256_hex(stored);
    let again = match start {
        Start::Root => due::again(due, tick, settings.every_updates, CODE_DIGEST),
        Start::After(_) => None,
    };
    let after_a_lost_job = again.is_some();
    let source_id = format!(
        "tick:{tick};capture:{capture_digest}{}",
        again.unwrap_or_default()
    );
    let capture_json = json!({
        "sha256": capture_digest,
        "schema": schema,
        "math_tick": tick,
        "t": t,
    });
    let mut tx = match checked_transaction(db, settings, due, Some(tick), contention, lock_wait)? {
        Checked::Ready(tx) => tx,
        Checked::Moved => return Ok(moved()),
        Checked::LockHeld(n) => {
            return Ok(Outcome::Skipped(format!("{LOCK_HELD_PREFIX} (skip {n})")));
        }
    };
    let (previous, expected_previous, skipped) = match start {
        Start::Root => (Value::Null, None, 0),
        Start::After(p) => {
            if !store::is_sole_tail(&mut tx, &settings.env, p.root_job_id, p.job_id)? {
                return Ok(moved());
            }
            let Some(expected_sha) = p.output_sha256.as_deref() else {
                return Ok(Outcome::Skipped(
                    "a result this admission is bound to is gone".into(),
                ));
            };
            let Some(prev_row) = store::result_meta(&mut tx, &settings.env, p.job_id)? else {
                return Ok(Outcome::Skipped(
                    "a result this admission is bound to is gone".into(),
                ));
            };
            if prev_row.root_job_id != p.root_job_id || prev_row.output_sha256 != expected_sha {
                return Ok(Outcome::Skipped(
                    "a result this admission is bound to is gone".into(),
                ));
            }
            (
                json!({
                    "job_id": p.job_id.to_string(),
                    "output_sha256": expected_sha,
                    "math_tick": p.tick,
                    "order_key": prev_row.order_key,
                }),
                Some(p.job_id),
                (tick - p.tick - 1).max(0),
            )
        }
    };
    let last_order =
        store::max_routing_order_key(&mut tx, &settings.env, view.zid, &view.chain_key)?;
    let order_key = store::next_routing_order_key(tick, last_order)?;
    store::put_input_with_digest(&mut tx, &settings.env, view.zid, &capture_digest, stored)?;
    let body = manifest(
        settings,
        view,
        rule,
        order_key,
        previous,
        capture_json,
        Value::Null,
        skipped,
    );
    let inputs: [&[u8]; 0] = [];
    let req = AdmitRequest {
        zid: view.zid,
        kind: crate::KIND,
        chain_key: &view.chain_key,
        source_id: &source_id,
        order_key,
        code_digest: CODE_DIGEST,
        priority: PRIORITY,
        max_attempts: MAX_ATTEMPTS,
        manifest: &body,
        expected_previous,
        inputs: &inputs,
        refused: None,
    };
    let admitted = admit_root(tx, &settings.env, &req)?;
    Ok(match admitted {
        Some(a) => Outcome::Admitted(Admitted {
            zid: view.zid,
            chain_key: view.chain_key.clone(),
            job_id: a.job_id,
            root_job_id: a.root_job_id,
            previous_job_id: a.previous_job_id,
            order_key,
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
    rule: &RuleRef,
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
            store::lock_routing_scope(&mut tx, &settings.env, view.zid, &view.chain_key)?;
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
                tick,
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
