//! The main loop (build spec §1.3): contract check (the installed contract
//! must be one the worker's class may start on), restart-journal recovery,
//! then LISTEN `polis_queue_wakeup_v1` with a poll fallback, the six-argument
//! `pq_claim` with the worker class (reply `owned` or `none`; a worker sees
//! only jobs of its class), admission of the class's stages only, the reaper
//! cadence and the readiness cadence.
use super::{
    child::{self, Claim},
    config::Config,
    journal::{self, Journal},
    readiness::{self, Counters, Snapshot, Transition},
    reaper::Reaper,
    rpc::{CONTRACTS, Rpc},
    shutdown,
    task::{self, Ctx, Pending},
    transport::Connector,
};
use crate::Completion;
use postgres::fallible_iterator::FallibleIterator;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, OnceLock},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const EXIT_CONFIG: i32 = 2;
pub const EXIT_CONTRACT: i32 = 3;

fn line(message: &str) {
    readiness::emit(&format!("polis_jobs {message}"));
}

fn claim_of(reply: &Value, owner: &str) -> Option<Claim> {
    let s = |k: &str| reply[k].as_str().map(str::to_owned);
    Some(Claim {
        env: s("env")?,
        job_id: s("job_id")?,
        run_id: s("run_id")?,
        attempt_id: s("attempt_id")?,
        owner_id: owner.to_owned(),
        lease_epoch: s("lease_epoch")?,
        stage: s("stage")?,
    })
}

/// One claim pass over the priority lanes. `Ok(None)` when nothing is ready.
fn claim_one(
    rpc: &mut Rpc,
    ctx: &Ctx,
    cfg: &Config,
    owner: &str,
) -> anyhow::Result<Option<(Claim, Value)>> {
    for priority in 0..=2i16 {
        let attempt = Uuid::new_v4().to_string();
        let args = [
            json!(cfg.env),
            json!(priority),
            json!(owner),
            json!(attempt),
            json!(cfg.lease_seconds),
            json!(cfg.worker_class.name()),
        ];
        let graph = cfg.stages.iter().any(|s| s.starts_with("graph_"));
        let mut args = args.to_vec();
        if graph {
            args.push(json!(
                cfg.stages.iter().cloned().collect::<Vec<_>>().join(",")
            ));
        }
        let reply = match rpc.call(if graph { "pd_graph_claim" } else { "pq_claim" }, &args)? {
            Completion::Committed(r) => r,
            Completion::Unknown(r) => {
                // Never reissue an uncertain claim: renew the exact token.
                if r["outcome"] != "owned" {
                    continue;
                }
                let hb = rpc.call(
                    "pq_heartbeat",
                    &[
                        json!(cfg.env),
                        r["job_id"].clone(),
                        json!(owner),
                        json!(attempt),
                        r["lease_epoch"].clone(),
                        json!(cfg.lease_seconds),
                    ],
                );
                match hb {
                    Ok(Completion::Committed(h)) if h["outcome"] == "owned" => r,
                    _ => {
                        // Maybe owned, never run: end it with honest proof (no
                        // child was spawned) so it cannot sit unconfirmed. If
                        // the claim never committed the call is simply fenced.
                        line(&format!(
                            "uncertain claim of job {} not renewed; ending it as claim_uncertain",
                            r["job_id"].as_str().unwrap_or("?")
                        ));
                        if let Ok(mut p) = ctx.pending.lock() {
                            p.push(Pending {
                                entry: journal::Entry {
                                    schema: journal::SCHEMA.into(),
                                    env: cfg.env.clone(),
                                    owner_id: owner.to_owned(),
                                    job_id: r["job_id"].as_str().unwrap_or_default().to_owned(),
                                    attempt_id: attempt.clone(),
                                    lease_epoch: r["lease_epoch"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .to_owned(),
                                    pgid: None,
                                    daemon_pid: std::process::id(),
                                    boot_id: cfg.boot_id.clone(),
                                    container_id: cfg.container_id.clone(),
                                },
                                code: Some("claim_uncertain".into()),
                            });
                        }
                        continue;
                    }
                }
            }
        };
        match reply["outcome"].as_str() {
            Some("owned") => {
                let claim = claim_of(&reply, owner)
                    .ok_or_else(|| anyhow::anyhow!("claim reply missing identity"))?;
                anyhow::ensure!(claim.attempt_id == attempt, "claim reply attempt mismatch");
                return Ok(Some((claim, reply)));
            }
            Some("none") => continue,
            other => anyhow::bail!("unexpected claim outcome {other:?}"),
        }
    }
    Ok(None)
}

fn retry_pending(ctx: &Ctx, rpc: &mut Rpc) {
    let items: Vec<Pending> = match ctx.pending.lock() {
        Ok(mut p) => std::mem::take(&mut *p),
        Err(_) => return,
    };
    let mut keep = vec![];
    for item in items {
        let e = &item.entry;
        let id = vec![
            json!(e.env),
            json!(e.job_id),
            json!(e.owner_id),
            json!(e.attempt_id),
            json!(e.lease_epoch),
        ];
        let (name, rest, reason) = if let Some(code) = &item.code {
            (
                "pq_fail",
                vec![json!(false), json!(code), json!(true)],
                code.as_str(),
            )
        } else {
            (
                "pq_end_attempt",
                vec![json!("confirm_exit"), Value::Null, json!(true)],
                "exit_confirmed",
            )
        };
        let mut args = id;
        args.extend(rest);
        match rpc.call(name, &args) {
            Ok(Completion::Committed(reply)) => {
                let _ = ctx.journal.remove(&e.attempt_id);
                let state = reply["state"].as_str().unwrap_or_default().to_owned();
                Transition {
                    env: e.env.clone(),
                    job_id: e.job_id.clone(),
                    attempt_id: Some(e.attempt_id.clone()),
                    from: "journal".into(),
                    to: reply["state"]
                        .as_str()
                        .or(reply["outcome"].as_str())
                        .unwrap_or("recorded")
                        .to_owned(),
                    reason: Some(format!(
                        "{reason}:{}",
                        reply["outcome"].as_str().unwrap_or_default()
                    )),
                    owner: ctx.owner.clone(),
                    ..Default::default()
                }
                .emit();
                super::scope::after_terminal(
                    rpc,
                    &ctx.counters,
                    &ctx.owner,
                    &e.env,
                    &e.job_id,
                    &state,
                );
            }
            Err(e) if !super::rpc::is_transient(&e) => {
                // A definite refusal by SQL: nothing to retry.
                let _ = ctx.journal.remove(&item.entry.attempt_id);
                line(&format!("journal entry dropped after refusal: {e}"));
            }
            Err(e) => {
                // Lock/statement timeout, failover, lost connection: keep the
                // entry and retry on the next reaper tick.
                line(&format!("journal entry kept for retry: {e}"));
                keep.push(item);
            }
            Ok(Completion::Unknown(_)) => keep.push(item),
        }
    }
    if let Ok(mut p) = ctx.pending.lock() {
        p.extend(keep);
    }
}

/// A journal entry of a host-bound journal written under another boot. The
/// binding is a file's contents, so a restored snapshot of the volume, or a
/// copied or template-baked identity file, passes it on a second machine
/// while the original may still run the attempt. Its exit is confirmed only
/// once the database shows the attempt's lease over (`lease_over`): a live
/// original keeps renewing it, so it is never confirmed; an honest reboot
/// waits at most one lease.
struct Waiting {
    entry: journal::Entry,
    /// Database time (seconds since the epoch) at which this daemon first
    /// read the job no longer held by this attempt.
    released_seen: Option<f64>,
}

fn recovery_line(entry: &journal::Entry, exit_proven: bool, reason: &str) {
    line(&format!(
        "graph_recovery {}",
        json!({"job_id":entry.job_id,"attempt_id":entry.attempt_id,"owner_id":entry.owner_id,"exit_proven":exit_proven,"reason":reason})
    ));
}

/// Whether the waiting entry's lease is over by database time. While its
/// attempt still holds the job, the lease is the job's `locked_until`. Once
/// the job is no longer held by it (expired and parked by a reaper,
/// cancelled, gone), the end of the lease is not on record, so one whole
/// lease of this daemon's is counted from the moment this daemon first read
/// it so.
fn lease_over(lease_seconds: u32, rpc: &mut Rpc, waiting: &mut Waiting) -> anyhow::Result<bool> {
    let (status, now, locked_until) = rpc.job_status_at(&waiting.entry.job_id)?;
    let e = &waiting.entry;
    let held = status["state"] == "running"
        && status["owner_id"].as_str() == Some(e.owner_id.as_str())
        && status["attempt_id"].as_str() == Some(e.attempt_id.as_str())
        && status["lease_epoch"].as_str() == Some(e.lease_epoch.as_str());
    if held {
        return Ok(locked_until.is_some_and(|until| until <= now));
    }
    let since = *waiting.released_seen.get_or_insert(now);
    Ok(now - since >= f64::from(lease_seconds))
}

/// Confirm each waiting entry whose lease is over (queued as `recover`
/// queues a provably gone one); keep the rest. A read that fails keeps the
/// entry: nothing is confirmed on a guess.
fn confirm_after_lease(ctx: &Ctx, rpc: &mut Rpc, waiting: Vec<Waiting>) -> Vec<Waiting> {
    let mut kept = vec![];
    for mut w in waiting {
        match lease_over(ctx.cfg.lease_seconds, rpc, &mut w) {
            Ok(true) => {
                recovery_line(&w.entry, true, "another_boot_lease_expired");
                if let Ok(mut p) = ctx.pending.lock() {
                    p.push(Pending {
                        entry: w.entry,
                        code: Some("daemon_restarted".into()),
                    });
                }
            }
            Ok(false) => kept.push(w),
            Err(e) => {
                line(&format!(
                    "journal entry {} kept: its lease could not be read ({e})",
                    w.entry.attempt_id
                ));
                kept.push(w);
            }
        }
    }
    kept
}

/// Recovery: every journaled attempt that is provably gone is confirmed with
/// `pq_fail(env, job, owner, attempt, epoch, false, 'daemon_restarted', true)`,
/// except that an entry of a host-bound journal from another boot waits for
/// its lease (`Waiting`); those are returned, to be read again at the reaper
/// cadence.
fn recover(ctx: &Ctx, rpc: &mut Rpc) -> Vec<Waiting> {
    let mut waiting = vec![];
    for entry in ctx.journal.entries() {
        if entry.env != ctx.cfg.env {
            continue;
        }
        let gone =
            journal::provably_gone(&entry, &ctx.cfg.boot_id, &ctx.cfg.container_id, &ctx.owner);
        if gone && ctx.cfg.journal_host_file.is_some() && entry.boot_id != ctx.cfg.boot_id {
            waiting.push(Waiting {
                entry,
                released_seen: None,
            });
            continue;
        }
        if ctx.cfg.journal_host_file.is_some() {
            line(&format!(
                "graph_recovery {}",
                json!({"job_id":entry.job_id,"attempt_id":entry.attempt_id,"owner_id":entry.owner_id,"exit_proven":gone,"reason":if gone { "retained_host_journal" } else { "process_exit_unconfirmed" }})
            ));
        }
        if !gone {
            line(&format!(
                "journal entry {} not provably gone; left in place",
                entry.attempt_id
            ));
            continue;
        }
        if let Ok(mut p) = ctx.pending.lock() {
            p.push(Pending {
                entry,
                code: Some("daemon_restarted".into()),
            });
        }
    }
    let waiting = confirm_after_lease(ctx, rpc, waiting);
    for w in &waiting {
        recovery_line(&w.entry, false, "another_boot_lease_live");
    }
    retry_pending(ctx, rpc);
    waiting
}

fn snapshot_line(ctx: &Ctx, progress: &str) -> String {
    let in_flight = ctx
        .in_flight
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    readiness::readiness_line(&Snapshot {
        env: &ctx.cfg.env,
        owner: &ctx.owner,
        identity: &ctx.cfg.identity,
        progress,
        in_flight,
        counters: &ctx.counters,
        transport: ctx.cfg.transport.name(),
        contract: ctx.contract(),
    })
}

/// Run the daemon; returns the process exit code.
pub fn run(cfg: Config) -> i32 {
    // Class math_compute is the math mode (`jobs::math`), which opens no
    // journal; this loop never runs it.
    if cfg.worker_class == super::config::WorkerClass::MathCompute {
        line("config refused: class math_compute runs in the math mode");
        return EXIT_CONFIG;
    }
    shutdown::install();
    child::become_subreaper();
    let journal = match Journal::open(&cfg.journal_dir) {
        Ok(j) => j,
        Err(e) => {
            line(&format!(
                "config refused: POLIS_JOBS_JOURNAL_DIR {} is not usable ({e})",
                cfg.journal_dir.display()
            ));
            return EXIT_CONFIG;
        }
    };
    if let Some(host_file) = &cfg.journal_host_file
        && let Err(error) = journal.bind_host(host_file)
    {
        line(&format!("config refused: journal host binding ({error})"));
        return EXIT_CONFIG;
    }
    let connector = match Connector::new(&cfg) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            line(&format!("config refused: {e}"));
            return EXIT_CONFIG;
        }
    };
    let owner = Uuid::new_v4().to_string();
    let ctx = Arc::new(Ctx {
        cfg: Arc::new(cfg),
        connector: connector.clone(),
        owner: owner.clone(),
        journal,
        counters: Counters::default(),
        pending: Mutex::new(vec![]),
        in_flight: Mutex::new(Default::default()),
        contract: OnceLock::new(),
    });
    let cfg = ctx.cfg.clone();
    line(&format!(
        "starting owner={owner} identity={} env={} class={} transport={} dsn={}",
        cfg.identity,
        cfg.env,
        cfg.worker_class.name(),
        cfg.transport.name(),
        cfg.redacted_dsn()
    ));
    let mut rpc = Rpc::new(connector.clone(), &cfg.env);
    // Contract: polis_queue_install.contract_version must read one the class
    // may start on (delphi: /2 or /3; large: /3 only).
    let mut failures = 0u32;
    loop {
        if shutdown::requested() {
            return 0;
        }
        match rpc.contract() {
            Ok(Some(v)) if cfg.worker_class.admits_contract(&v) => {
                let _ = ctx.contract.set(v);
                break;
            }
            Ok(found) => {
                line(&format!(
                    "contract missing: polis_queue_install.contract_version is {}; class {} needs {} (known: {})",
                    found.as_deref().unwrap_or("absent"),
                    cfg.worker_class.name(),
                    cfg.worker_class.contracts().join(" or "),
                    CONTRACTS.join(", ")
                ));
                return EXIT_CONTRACT;
            }
            Err(e) if e.to_string().starts_with("queue_login_boundary") => {
                line(&format!("config refused: {e}"));
                return EXIT_CONFIG;
            }
            Err(e) => {
                failures += 1;
                if failures > 2 {
                    readiness::emit(&snapshot_line(&ctx, "degraded"));
                }
                line(&format!("database unreachable at start: {e}"));
                std::thread::sleep(cfg.poll);
            }
        }
    }
    if cfg.stages.iter().any(|s| s.starts_with("graph_")) && ctx.contract() != "polis-queue/5" {
        line("graph stages require polis-queue/5");
        return EXIT_CONTRACT;
    }
    let mut waiting = recover(&ctx, &mut rpc);
    let mut listener: Option<postgres::Client> = rpc.listener().ok();
    let mut jobs: Vec<JoinHandle<()>> = vec![];
    let mut reaper = Reaper::new(cfg.lease_seconds, cfg.reap_interval);
    let mut next_reap = Instant::now();
    let mut next_ready = Instant::now();
    let mut next_poll = Instant::now();
    let mut wake = true;
    let mut db_failures = 0u32;
    while !shutdown::requested() {
        let before = jobs.len();
        jobs.retain(|h| !h.is_finished());
        if jobs.len() < before {
            wake = true;
        }
        if Instant::now() >= next_poll {
            wake = true;
            next_poll = Instant::now() + cfg.poll;
        }
        while wake && jobs.len() < cfg.concurrency && !shutdown::requested() {
            match claim_one(&mut rpc, &ctx, &cfg, &owner) {
                Ok(Some((claim, reply))) => {
                    db_failures = 0;
                    Counters::bump(&ctx.counters.claimed);
                    if !cfg.stages.contains(&claim.stage) {
                        // Map 1 D8: refused at claim; no child is spawned.
                        task::refuse_without_child(&ctx, &mut rpc, &claim, true, "unknown_stage");
                        continue;
                    }
                    Transition {
                        env: claim.env.clone(),
                        job_id: claim.job_id.clone(),
                        run_id: Some(claim.run_id.clone()),
                        attempt_id: Some(claim.attempt_id.clone()),
                        stage: Some(claim.stage.clone()),
                        from: "queued".into(),
                        to: "running".into(),
                        owner: owner.clone(),
                        ..Default::default()
                    }
                    .emit();
                    let ctx2 = ctx.clone();
                    jobs.push(std::thread::spawn(move || task::run(ctx2, claim, reply)));
                }
                Ok(None) => {
                    db_failures = 0;
                    wake = false;
                }
                Err(e) => {
                    db_failures += 1;
                    line(&format!("claim failed: {e}"));
                    wake = false;
                }
            }
        }
        if Instant::now() >= next_reap {
            next_reap = Instant::now() + cfg.reap_interval;
            // Before the reaper below parks an expired attempt, so that an
            // honest reboot's entry is confirmed at the tick its lease ends.
            if !waiting.is_empty() {
                waiting = confirm_after_lease(&ctx, &mut rpc, waiting);
            }
            retry_pending(&ctx, &mut rpc);
            if ctx.contract() == "polis-queue/5"
                && let Err(e) = rpc.committed("pd_graph_reconcile", &[json!(cfg.env)])
            {
                line(&format!("graph release reconciliation failed: {e}"));
            }
            if let Err(e) = reaper.tick(&mut rpc, cfg.worker_class.name(), &owner, &ctx.counters) {
                db_failures += 1;
                line(&format!("reap failed: {e}"));
            }
        }
        if Instant::now() >= next_ready {
            next_ready = Instant::now() + cfg.readiness;
            let progress = if db_failures > 2 {
                "degraded"
            } else if jobs.is_empty() {
                "idle"
            } else {
                "running"
            };
            readiness::emit(&snapshot_line(&ctx, progress));
        }
        // Wait for a wakeup notification, in short slices so that a finished
        // job, a signal or a due tick is noticed promptly.
        let mut lost = false;
        match listener.as_mut() {
            Some(l) => {
                let mut notes = l.notifications();
                let mut it = notes.timeout_iter(Duration::from_millis(250));
                match it.next() {
                    Ok(Some(_)) => {
                        wake = true;
                        while let Ok(Some(_)) = it.next() {}
                    }
                    Ok(None) => {}
                    Err(_) => lost = true,
                }
            }
            None => {
                std::thread::sleep(Duration::from_millis(250));
                listener = rpc.listener().ok();
            }
        }
        if lost {
            listener = None;
        }
    }
    readiness::emit(&snapshot_line(&ctx, "draining"));
    for h in jobs {
        let _ = h.join();
    }
    retry_pending(&ctx, &mut rpc);
    readiness::emit(&snapshot_line(&ctx, "draining"));
    line("stopped");
    0
}
