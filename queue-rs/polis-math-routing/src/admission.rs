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
use polis_queue_adapter::jobs::math::pace::Pace;
use polis_queue_adapter::jobs::math::store::{
    self, Admit, AdmitRequest, ChainKey, ChainState, RefusedInput,
};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::{
    TIMED_OUT, described, of_the_database, of_the_document, sql_state,
};
use polis_routing_plan::RuleConfig;
use postgres::Client;
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

/// The schema of the admission manifest of a routing weights job.
pub const ADMISSION_SCHEMA: &str = "polis-math.routing-admission/1";

/// The queue priority of a routing weights job.
pub const PRIORITY: i16 = 1;

/// One attempt: a failure is answered by the next change of an input, never
/// by the queue's backoff.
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
    pace.begin_pass();
    let started = Instant::now();
    // One statement for the whole list; a list that cannot be read is asked
    // for again by the next pass, after the loop's longer wait.
    let due = pool
        .session(Session::Due)
        .and_then(|read| due::due(read, settings));
    let go_on = pace.after(started.elapsed());
    let due = due?;
    let mut report = PassReport::default();
    if !go_on {
        return Ok(report);
    }
    for d in due {
        if pace.pass_is_over() {
            break;
        }
        let about = about(d.view.zid, &d.view.chain_key);
        if pace.is_aside(&about) {
            continue;
        }
        let started = Instant::now();
        let acted = act(db, pool, settings, &d);
        let go_on = pace.after(started.elapsed());
        match acted {
            Ok(acted) => {
                pace.is_well(&about);
                let slow = matches!(&acted.outcome, Outcome::Refused(r) if r.timed_out());
                report.acted.push(acted);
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

/// Acts on one due chain: ends it first if the rule says so, then captures,
/// decodes and admits (or stores the refusal).
pub fn act(
    db: &mut Client,
    pool: &mut ReadPool,
    settings: &RoutingSettings,
    due: &Due,
) -> Result<Acted> {
    let view = &due.view;
    let acted = |ended: Option<End>, outcome| Acted {
        zid: view.zid,
        chain_key: view.chain_key.clone(),
        ended,
        outcome,
    };
    if let Some(end) = &due.end
        && !end_chain(db, &settings.env, end)?
    {
        return Ok(acted(
            None,
            Outcome::Skipped("the chain moved since the due query".into()),
        ));
    }
    let ended = due.end.clone();
    let Some(start) = &due.start else {
        return Ok(acted(ended, Outcome::Ended));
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
            return Ok(acted(ended, Outcome::Skipped("no math_main row".into())));
        }
        Err(CaptureError::Uncommitted { .. }) => {
            return Ok(acted(ended, Outcome::Skipped("uncommitted math".into())));
        }
        Err(CaptureError::TooLarge {
            bytes,
            limit,
            math_tick,
        }) => {
            if !still_due(due, math_tick, settings) {
                return Ok(acted(ended, Outcome::Skipped(no_newer(math_tick))));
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
            )?;
            return Ok(acted(ended, refused));
        }
        Err(CaptureError::Shape { field, math_tick }) => {
            // The tick the capture read, as for any other refusal.
            if !still_due(due, math_tick, settings) {
                return Ok(acted(ended, Outcome::Skipped(no_newer(math_tick))));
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
            )?;
            return Ok(acted(ended, refused));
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
            )?;
            return Ok(acted(ended, refused));
        }
        Err(CaptureError::Database(e)) => {
            return Err(anyhow::Error::new(e).context("routing_capture_database"));
        }
    };
    let tick = capture.math_tick();
    if !still_due(due, tick, settings) {
        return Ok(acted(ended, Outcome::Skipped(no_newer(tick))));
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
        )?;
        return Ok(acted(ended, refused));
    }
    let outcome = admit(db, settings, due, start, &capture, &stored, &rule)?;
    Ok(acted(ended, outcome))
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

/// Ends a chain as the due query saw it: only if it is still active and
/// its newest job is still the one the query read (and, for a stop, that job
/// is still dead or cancelled). The chain's queued jobs are then cancelled
/// by the math worker's ended-chain sweep; the claim never starts a job of a
/// chain that is not active.
pub fn end_chain(db: &mut Client, env: &str, end: &End) -> Result<bool> {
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
        } => (root_job_id, tail_job_id, "superseded", reason, ""),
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
fn admit(
    db: &mut Client,
    settings: &RoutingSettings,
    due: &Due,
    start: &Start,
    capture: &RoutingCapture,
    stored: &[u8],
    rule: &RuleConfig,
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
    Ok(match store::admit(db, &settings.env, &req)? {
        Admit::Admitted(a) => Outcome::Admitted(Admitted {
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
        Admit::Stale(_) => Outcome::Skipped("the chain moved since the due query".into()),
    })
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
            let n = db.execute(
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
            Ok(if n == 1 {
                refused(p.root_job_id)
            } else {
                Outcome::Skipped("the chain moved since the due query".into())
            })
        }
        Start::Root => {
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
                let n = db.execute(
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
            Ok(match store::admit(db, &settings.env, &req)? {
                Admit::Admitted(a) => refused(a.root_job_id),
                Admit::Stale(_) => {
                    Outcome::Skipped("a chain became active since the due query".into())
                }
            })
        }
    }
}
