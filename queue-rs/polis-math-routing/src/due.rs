//! When a routing weights chain is due: one statement over stored rows, and
//! the rule that reads it.
//!
//! For each listed conversation and rule (a chain key), the statement reads
//! the Python engine's `math_main` row under the served label (its
//! `math_tick` and `modified` only, never the document), the chain of that
//! key that matters (the active one, else the newest that ended), that
//! chain's newest job (the admission no other admission names as previous),
//! the job's state from the queue (one of the five columns 000051 lets the
//! worker read), its result's output digest and code identity, and the
//! chain's newest result's code identity. Oldest waiting update first
//! (`math_main.modified`).
//!
//! The rule (`decide`), counted in math updates and never in time:
//! - no row, or `math_tick` below 0: not due;
//! - no chain: a root is due;
//! - an active chain whose newest job is dead or cancelled: it is stopped
//!   with that reason, and a new root is due when a new one would be after a
//!   stopped chain (below);
//! - a chain, ended or just stopped, whose newest job was LOST: a new root is
//!   due at once, once per build (below);
//! - an active chain whose newest admitted or refused tick is above the
//!   stored tick: the tick went down; the chain is superseded and a new root
//!   is due;
//! - an active chain whose newest job has not succeeded: not due (one job in
//!   flight per chain);
//! - an active chain whose newest result names another code identity than
//!   the worker's: superseded, and a new root is due;
//! - an active chain: due when the stored tick has moved at least k updates
//!   past the newest tick it admitted or refused; the job continues from the
//!   newest one, and a surge takes the newest tick;
//! - a stopped chain with a recorded terminal step failure: no new root until
//!   the operator marks the chain superseded;
//! - any other ended chain: a new root is due when the
//!   stored tick has moved at least k updates past the newest tick it
//!   admitted or refused, or went below it, or when its newest result names
//!   another code identity.
//!
//! The queue records a reaped lease as `lease_expired`. A dead tail with
//! no chain reason is only a candidate for recovery: admission checks its
//! committed queue error before acting. The five transient worker errors
//! also permit bounded recovery. A terminal step failure holds the key
//! across ticks and builds until the operator supersedes the stopped root.
//! Capture refusals use a separate watermark.
//!
//! What bounds it is stored too: the new root's source id names the same
//! update and, after `;again:`, the first characters of the code identity
//! that does it again, beside those the lost job's source id already named.
//! A build that a lost job's source id names does not do it again, so a job
//! that is lost every time ends after one repeat for each build, also while
//! two builds run side by side.
//!
//! The code identity compared is the one this build carries
//! (`crate::CODE_DIGEST`), the same constant the admission records and the
//! run reports, so a chain completed by this build is never due again on the
//! same update.
//!
//! The same rows give the same answer to any worker after any restart.
use crate::settings::RoutingSettings;
use anyhow::{Result, anyhow};
use polis_queue_adapter::jobs::math::store::{ChainKey, ChainState};
use postgres::GenericClient;
use uuid::Uuid;

/// The due query. `$1` the queue env, `$2` and `$3` the conversations and
/// chain keys (one pair per chain), `$4` the served math label. Plain
/// `SELECT`s: `ACCESS SHARE` on every table it reads.
pub const DUE_SQL: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, m.math_tick::int8 AS math_tick, m.modified::int8 AS modified, \
       c.root_job_id, c.state, c.refused_order_key, c.last_failure_reason, \
       (c.state = 'stopped' AND c.last_failure_reason IS NULL \
        AND c.state_reason LIKE 'job % is dead%' AND (q.state IS DISTINCT FROM 'dead' \
             OR split_part(c.state_reason,' ',2) IS DISTINCT FROM t.job_id::text)) \
        IS TRUE AS missing_dead_tail, \
       t.job_id AS tail_job_id, t.source_id AS tail_source_id, q.state AS tail_state, \
       tr.output_sha256 AS tail_output_sha256, tr.code_digest AS tail_code_digest, \
       nr.code_digest AS newest_code_digest \
FROM want w \
LEFT JOIN public.math_main m ON m.zid = w.zid AND m.math_env = $4::text \
LEFT JOIN LATERAL ( \
  SELECT c.root_job_id, c.state, c.refused_order_key, c.last_failure_reason, c.state_reason, c.chain_key \
  FROM public.math_job_chains c \
  WHERE c.env = $1::text AND c.zid = w.zid AND c.kind = 'routing_weights' \
    AND c.chain_key = w.chain_key \
  ORDER BY (c.state = 'active') DESC, c.created_at DESC, c.root_job_id DESC LIMIT 1) c ON true \
LEFT JOIN LATERAL ( \
  SELECT a.job_id, a.source_id FROM public.math_job_admissions a \
  WHERE a.env = $1::text AND a.root_job_id = c.root_job_id \
    AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
      WHERE b.env = a.env AND b.root_job_id = a.root_job_id AND b.previous_job_id = a.job_id) \
  ORDER BY a.created_at DESC, a.job_id DESC LIMIT 1) t ON true \
LEFT JOIN public.polis_queue_jobs q ON q.env = $1::text AND q.job_id = t.job_id \
LEFT JOIN public.math_job_results tr ON tr.env = $1::text AND tr.job_id = t.job_id \
LEFT JOIN LATERAL ( \
  SELECT r.code_digest FROM public.math_job_results r \
  WHERE r.env = $1::text AND r.chain_key = c.chain_key AND r.root_job_id = c.root_job_id \
  ORDER BY r.order_key DESC, r.job_id LIMIT 1) nr ON true \
ORDER BY m.modified ASC NULLS LAST, w.zid, w.chain_key";

/// What the math worker records on a chain when the database went away under
/// its job (the job's context, the step's reads or the finish), or when the
/// step's thread could not be started. None of them says anything about the
/// input.
pub const LOST_REASONS: [&str; 5] = [
    "math_context_unreadable",
    "math_reads_failed",
    "routing_reads_failed",
    "math_finish_failed",
    "math_step_not_started",
];

/// Before the builds that did a lost job again, in a source id.
const AGAIN: &str = ";again:";
/// How much of a build's code identity names it there.
const BUILD_LEN: usize = 12;
/// The most builds a source id names (it holds 256 characters).
const MAX_AGAIN: usize = 8;

/// A source id as the update it names and the builds that did it again after
/// a lost job (none, for most). None when what follows `;again:` is not a
/// list of builds.
pub fn split_again(source_id: &str) -> Option<(&str, Vec<&str>)> {
    let Some((update, builds)) = source_id.split_once(AGAIN) else {
        return Some((source_id, vec![]));
    };
    let builds: Vec<&str> = builds.split(',').collect();
    let named = |b: &&str| {
        b.len() == BUILD_LEN && b.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    };
    (builds.len() <= MAX_AGAIN && builds.iter().all(named)).then_some((update, builds))
}

/// A chain's newest job, as the due query read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tail {
    pub job_id: Uuid,
    /// The update it was admitted for (and the builds that did it again).
    pub source_id: String,
    /// The `math_tick` its source id names.
    pub tick: i64,
    /// Its queue state; none when the queue no longer holds it.
    pub state: Option<String>,
    pub output_sha256: Option<String>,
    pub code_digest: Option<String>,
}

/// The chain of a key that matters: the active one, else the newest ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRead {
    pub root_job_id: Uuid,
    pub state: ChainState,
    pub refused_order_key: Option<i64>,
    /// The reason its newest failed attempt recorded; none when none was.
    pub last_failure_reason: Option<String>,
    /// A legacy stop names a dead job whose queue record is no longer the tail.
    pub missing_dead_tail: bool,
    pub tail: Option<Tail>,
    pub newest_code_digest: Option<String>,
}

impl ChainRead {
    fn has_terminal_failure(&self) -> bool {
        self.last_failure_reason
            .as_deref()
            .is_some_and(|reason| !LOST_REASONS.contains(&reason))
    }

    /// Whether the newest job died before it could answer its input.
    fn lost(&self) -> bool {
        self.tail.as_ref().and_then(|t| t.state.as_deref()) == Some("dead")
            && !self.has_terminal_failure()
    }

    /// The builds a root that does the newest job again names: those its
    /// source id names and this one. None when the job was neither lost nor a
    /// repeat of a lost one that ended without a result, when the stored update
    /// has since been refused, when this build already did it again, or when
    /// there is no room to name it.
    fn again(&self, tick: i64, code: &str) -> Option<String> {
        let tail = self.tail.as_ref()?;
        let (_, mut builds) = split_again(&tail.source_id)?;
        let dead_repeat = tail.state.as_deref() == Some("dead") && !builds.is_empty();
        if !(self.lost() || dead_repeat) || self.refused_order_key.is_some_and(|r| tick <= r) {
            return None;
        }
        let mine = code.get(..BUILD_LEN)?;
        if builds.contains(&mine) || builds.len() >= MAX_AGAIN {
            return None;
        }
        builds.push(mine);
        Some(format!("{AGAIN}{}", builds.join(",")))
    }
}

/// What the due query read for one conversation and rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainView {
    pub zid: i32,
    pub chain_key: ChainKey,
    /// The stored `math_tick` under the served label; none without a row.
    pub math_tick: Option<i64>,
    /// The row's `modified` (the order of waiting updates).
    pub modified: Option<i64>,
    pub chain: Option<ChainRead>,
}

/// Why a chain is not due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotDue {
    /// No `math_main` row under the served label.
    NoMath,
    /// `math_tick` below 0: no math committed.
    Uncommitted,
    /// The chain's newest job has not finished.
    InFlight { job_id: Uuid },
    /// A terminal step failure holds this chain until it is superseded.
    Stopped,
    /// The stored tick has moved `advanced` updates (fewer than k).
    Waiting { advanced: i64 },
    /// A stored row the rule cannot read.
    Broken(String),
}

/// A chain ended before anything is admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Its newest job is dead or cancelled.
    Stop {
        root_job_id: Uuid,
        tail_job_id: Uuid,
        reason: String,
    },
    /// The tick went down, or the code identity changed.
    Supersede {
        root_job_id: Uuid,
        tail_job_id: Uuid,
        reason: String,
    },
}

/// The job the next one continues from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Previous {
    pub root_job_id: Uuid,
    pub job_id: Uuid,
    pub tick: i64,
    pub output_sha256: Option<String>,
    /// The newest tick the chain refused, if newer than its newest job's.
    pub refused_order_key: Option<i64>,
}

/// What admission is to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// A new chain.
    Root,
    /// The next job of the active chain.
    After(Previous),
}

/// What the rule says for one chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    NotDue(NotDue),
    /// End a chain, start a job, or both (end first).
    Act {
        end: Option<End>,
        start: Option<Start>,
    },
}

/// A chain the rule acts on, with what the due query read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub view: ChainView,
    pub end: Option<End>,
    pub start: Option<Start>,
}

/// The tick a source id names: `tick:<math_tick>;...`.
pub fn tick_of(source_id: &str) -> Option<i64> {
    let rest = source_id.strip_prefix("tick:")?;
    let (tick, _) = rest.split_once(';')?;
    if tick.is_empty() || !tick.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return None;
    }
    tick.parse().ok()
}

fn chain_state(name: &str) -> Result<ChainState> {
    Ok(match name {
        "active" => ChainState::Active,
        "stopped" => ChainState::Stopped,
        "superseded" => ChainState::Superseded,
        _ => return Err(anyhow!("routing_chain_state {name}")),
    })
}

/// Runs the due query for every chain the settings keep.
pub fn read_views(
    read: &mut impl GenericClient,
    settings: &RoutingSettings,
) -> Result<Vec<ChainView>> {
    read_chains(read, settings, &settings.chains())
}

pub(crate) fn read_chains(
    read: &mut impl GenericClient,
    settings: &RoutingSettings,
    chains: &[(i32, ChainKey)],
) -> Result<Vec<ChainView>> {
    let zids: Vec<i32> = chains.iter().map(|(z, _)| *z).collect();
    let keys: Vec<String> = chains.iter().map(|(_, k)| k.as_str().to_owned()).collect();
    let rows = read.query(DUE_SQL, &[&settings.env, &zids, &keys, &settings.math_env])?;
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        let root: Option<Uuid> = row.try_get("root_job_id")?;
        let chain = match root {
            None => None,
            Some(root_job_id) => {
                let state: String = row.try_get("state")?;
                let tail_job: Option<Uuid> = row.try_get("tail_job_id")?;
                let tail = match tail_job {
                    None => None,
                    Some(job_id) => {
                        let source: String = row.try_get("tail_source_id")?;
                        let tick = tick_of(&source)
                            .ok_or_else(|| anyhow!("routing_source_id_without_tick {job_id}"))?;
                        Some(Tail {
                            job_id,
                            source_id: source,
                            tick,
                            state: row.try_get("tail_state")?,
                            output_sha256: row.try_get("tail_output_sha256")?,
                            code_digest: row.try_get("tail_code_digest")?,
                        })
                    }
                };
                Some(ChainRead {
                    root_job_id,
                    state: chain_state(&state)?,
                    refused_order_key: row.try_get("refused_order_key")?,
                    last_failure_reason: row.try_get("last_failure_reason")?,
                    missing_dead_tail: row.try_get("missing_dead_tail")?,
                    tail,
                    newest_code_digest: row.try_get("newest_code_digest")?,
                })
            }
        };
        views.push(ChainView {
            zid: row.try_get("zid")?,
            chain_key: ChainKey::parse(&row.try_get::<_, String>("chain_key")?)?,
            math_tick: row.try_get("math_tick")?,
            modified: row.try_get("modified")?,
            chain,
        });
    }
    Ok(views)
}

/// The due query and the rule: every chain that is to be ended or started,
/// oldest waiting update first.
pub fn due(read: &mut impl GenericClient, settings: &RoutingSettings) -> Result<Vec<Due>> {
    Ok(read_views(read, settings)?
        .into_iter()
        .filter_map(
            |view| match decide(&view, settings.every_updates, crate::CODE_DIGEST) {
                Decision::NotDue(_) => None,
                Decision::Act { end, start } => Some(Due { view, end, start }),
            },
        )
        .collect())
}

/// Where a refused update that would have started a new root is recorded:
/// on the ended chain the due query read (or the one this action stops), when
/// that chain is due again only because the tick moved at least k updates
/// past the newest tick it admitted or refused, under the same code identity.
/// One guarded `UPDATE` then records it there, and no chain or queue job is
/// made for it. None when the key has no chain, the tick went down, the code
/// identity changed, or this action supersedes the chain: a stopped root
/// records the refusal then, once for each such event (recording it on the
/// old chain could leave that chain due on every pass).
pub fn refusal_home(due: &Due, tick: i64, k: u32, code: &str) -> Option<(Uuid, ChainState)> {
    let chain = due.view.chain.as_ref()?;
    let state = match (&due.end, chain.state) {
        (Some(End::Stop { .. }), _) => ChainState::Stopped,
        (Some(End::Supersede { .. }), _) | (None, ChainState::Active) => return None,
        (None, ended) => ended,
    };
    let base = newest(chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key)?;
    let same_code = chain
        .newest_code_digest
        .as_deref()
        .is_none_or(|c| c == code);
    (same_code && tick >= base.saturating_add(i64::from(k.max(1))))
        .then_some((chain.root_job_id, state))
}

fn newest(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, None) => a,
        (None, b) => b,
    }
}

/// After a chain ended (or with none), whether a new root is due: the tick
/// moved at least k past the newest tick admitted or refused, or went below
/// it, or the newest result names another code identity.
fn restart(tick: i64, base: Option<i64>, k: i64, newest_code: Option<&str>, code: &str) -> bool {
    let moved = match base {
        None => true,
        Some(b) => tick < b || tick >= b.saturating_add(k),
    };
    moved || newest_code.is_some_and(|c| c != code)
}

/// What the source id of a due root ends with when it is due only because
/// the chain's newest job was lost (or was a repeat of a lost one, refused by
/// another build), at the captured `tick`; none when it is due by the update
/// or by the chain's newest result.
pub fn again(due: &Due, tick: i64, k: u32, code: &str) -> Option<String> {
    let chain = due.view.chain.as_ref()?;
    let base = newest(chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key);
    let newest_code = chain.newest_code_digest.as_deref();
    if restart(tick, base, i64::from(k.max(1)), newest_code, code) {
        return None;
    }
    chain.again(tick, code)
}

/// The rule, over what the due query read. `k` is the number of updates
/// that make a chain due again; `code` the worker's code identity.
pub fn decide(view: &ChainView, k: u32, code: &str) -> Decision {
    let Some(tick) = view.math_tick else {
        return Decision::NotDue(NotDue::NoMath);
    };
    if tick < 0 {
        return Decision::NotDue(NotDue::Uncommitted);
    }
    let k = i64::from(k.max(1));
    let Some(chain) = &view.chain else {
        return Decision::Act {
            end: None,
            start: Some(Start::Root),
        };
    };
    if chain.missing_dead_tail {
        return Decision::NotDue(NotDue::Broken("dead job disposition unavailable".into()));
    }
    if chain.state == ChainState::Stopped && chain.has_terminal_failure() {
        return Decision::NotDue(NotDue::Stopped);
    }
    let base = newest(chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key);
    let newest_code = chain.newest_code_digest.as_deref();
    let new_root =
        || restart(tick, base, k, newest_code, code) || chain.again(tick, code).is_some();
    if chain.state != ChainState::Active {
        return if new_root() {
            Decision::Act {
                end: None,
                start: Some(Start::Root),
            }
        } else {
            Decision::NotDue(NotDue::Waiting {
                advanced: base.map_or(0, |b| tick - b),
            })
        };
    }
    let Some(tail) = &chain.tail else {
        return Decision::NotDue(NotDue::Broken(format!(
            "active chain {} has no job",
            chain.root_job_id
        )));
    };
    let base = base.unwrap_or(tail.tick);
    let root = chain.root_job_id;
    if let Some(state @ ("dead" | "cancelled")) = tail.state.as_deref() {
        let end = End::Stop {
            root_job_id: root,
            tail_job_id: tail.job_id,
            reason: format!("job {} is {state}", tail.job_id),
        };
        let start = (!chain.has_terminal_failure() && new_root()).then_some(Start::Root);
        return Decision::Act {
            end: Some(end),
            start,
        };
    }
    if tick < base {
        return Decision::Act {
            end: Some(End::Supersede {
                root_job_id: root,
                tail_job_id: tail.job_id,
                reason: format!("math_tick went down from {base} to {tick}"),
            }),
            start: Some(Start::Root),
        };
    }
    // A job the queue no longer holds has finished (only a finished job can
    // be deleted); any other state is in flight.
    if tail.state.as_deref().is_some_and(|s| s != "succeeded") {
        return Decision::NotDue(NotDue::InFlight {
            job_id: tail.job_id,
        });
    }
    if tail.code_digest.as_deref().is_some_and(|c| c != code) {
        return Decision::Act {
            end: Some(End::Supersede {
                root_job_id: root,
                tail_job_id: tail.job_id,
                reason: "code identity changed".into(),
            }),
            start: Some(Start::Root),
        };
    }
    if tick >= base.saturating_add(k) {
        return Decision::Act {
            end: None,
            start: Some(Start::After(Previous {
                root_job_id: root,
                job_id: tail.job_id,
                tick: tail.tick,
                output_sha256: tail.output_sha256.clone(),
                refused_order_key: chain.refused_order_key,
            })),
        };
    }
    Decision::NotDue(NotDue::Waiting {
        advanced: tick - base,
    })
}

/// Metadata snapshot of one `public.math_routing_heads` row from `HEAD_DUE_SQL`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadRead {
    pub published_job_id: Option<Uuid>,
    pub revision: i64,
    pub build_rank: i64,
    pub build_digest: Option<String>,
}

/// Extended due view for migration `000061` (`math_routing_heads`): reads only
/// metadata from `math_main`, `math_routing_heads`, `math_job_chains`,
/// `math_job_admissions`, `polis_queue_jobs`, `polis_queue_runs`,
/// `math_job_results`, and the tail's bound manifest in `math_job_inputs`.
/// Never reads `math_main.data`.
#[derive(Clone, Debug)]
pub struct HeadChainView {
    pub view: ChainView,
    pub last_vote_timestamp: Option<i64>,
    pub head: Option<HeadRead>,
    pub chain_state_reason: Option<String>,
    pub refused_source_id: Option<String>,
    pub refused_reason: Option<String>,
    pub chain_age_secs: Option<f64>,
    pub tail_age_secs: Option<f64>,
    pub tail_manifest_schema: Option<String>,
    pub tail_manifest_modified: Option<i64>,
    pub tail_manifest_vote_ts: Option<i64>,
    pub tail_has_manifest_modified: bool,
}

pub const HEAD_DUE_SQL: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, \
       m.math_tick::int8 AS math_tick, \
       m.modified::int8 AS modified, \
       m.last_vote_timestamp::int8 AS last_vote_timestamp, \
       h.published_job_id AS head_published_job_id, \
       h.revision AS head_revision, \
       h.build_rank AS head_build_rank, \
       h.build_digest AS head_build_digest, \
       c.root_job_id, c.state, c.state_reason, c.refused_order_key, \
       c.refused_source_id, c.refused_reason, c.last_failure_reason, \
       EXTRACT(EPOCH FROM (clock_timestamp() - c.updated_at))::float8 AS chain_age_secs, \
       (c.state = 'stopped' AND c.last_failure_reason IS NULL \
        AND c.state_reason LIKE 'job % is dead%' AND (q.state IS DISTINCT FROM 'dead' \
             OR split_part(c.state_reason,' ',2) IS DISTINCT FROM t.job_id::text)) \
        IS TRUE AS missing_dead_tail, \
       t.job_id AS tail_job_id, t.source_id AS tail_source_id, q.state AS tail_state, \
       EXTRACT(EPOCH FROM (clock_timestamp() - q.updated_at))::float8 AS tail_age_secs, \
       tr.output_sha256 AS tail_output_sha256, tr.code_digest AS tail_code_digest, \
       nr.code_digest AS newest_code_digest, \
       CASE WHEN tr.input_digest IS NOT NULL \
              OR (m.math_tick IS NOT NULL AND split_part(t.source_id, ';', 1) = 'tick:' || m.math_tick::text) \
            THEN mi.body ELSE NULL END AS tail_manifest_body \
FROM want w \
LEFT JOIN public.math_main m ON m.zid = w.zid AND m.math_env = $4::text \
LEFT JOIN public.math_routing_heads h \
  ON h.env = $1::text AND h.zid = w.zid AND h.chain_key = w.chain_key \
LEFT JOIN LATERAL ( \
  SELECT c.root_job_id, c.state, c.state_reason, c.refused_order_key, \
         c.refused_source_id, c.refused_reason, c.last_failure_reason, \
         c.updated_at, c.chain_key \
  FROM public.math_job_chains c \
  WHERE c.env = $1::text AND c.zid = w.zid AND c.kind = 'routing_weights' \
    AND c.chain_key = w.chain_key \
  ORDER BY (c.state = 'active') DESC, c.created_at DESC, c.root_job_id DESC LIMIT 1) c ON true \
LEFT JOIN LATERAL ( \
  SELECT a.job_id, a.source_id FROM public.math_job_admissions a \
  WHERE a.env = $1::text AND a.root_job_id = c.root_job_id \
    AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
      WHERE b.env = a.env AND b.root_job_id = a.root_job_id AND b.previous_job_id = a.job_id) \
  ORDER BY a.created_at DESC, a.job_id DESC LIMIT 1) t ON true \
LEFT JOIN public.polis_queue_jobs q ON q.env = $1::text AND q.job_id = t.job_id \
LEFT JOIN public.math_job_results tr ON tr.env = $1::text AND tr.job_id = t.job_id \
LEFT JOIN LATERAL ( \
  SELECT mi_man.body \
  FROM public.math_job_inputs mi_frame \
  JOIN public.math_job_inputs mi_man \
    ON mi_man.env = mi_frame.env \
   AND mi_man.zid = mi_frame.zid \
   AND mi_man.digest = COALESCE((convert_from(mi_frame.body, 'UTF8')::jsonb)->>'manifest_sha256', mi_frame.digest) \
  WHERE mi_frame.env = $1::text AND mi_frame.zid = w.zid \
    AND tr.input_digest IS NOT NULL \
    AND m.math_tick IS NOT NULL \
    AND split_part(t.source_id, ';', 1) = 'tick:' || m.math_tick::text \
    AND mi_frame.digest = tr.input_digest \
  LIMIT 1) mi ON true \
LEFT JOIN LATERAL ( \
  SELECT r.code_digest FROM public.math_job_results r \
  WHERE r.env = $1::text AND r.chain_key = c.chain_key AND r.root_job_id = c.root_job_id \
  ORDER BY r.order_key DESC, r.job_id LIMIT 1) nr ON true \
ORDER BY m.modified ASC NULLS LAST, w.zid, w.chain_key";

pub(crate) fn read_head_chains(
    read: &mut impl GenericClient,
    settings: &RoutingSettings,
    chains: &[(i32, ChainKey)],
) -> Result<Vec<HeadChainView>> {
    let zids: Vec<i32> = chains.iter().map(|(z, _)| *z).collect();
    let keys: Vec<String> = chains.iter().map(|(_, k)| k.as_str().to_owned()).collect();
    let rows = read.query(
        HEAD_DUE_SQL,
        &[&settings.env, &zids, &keys, &settings.math_env],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let root: Option<Uuid> = row.try_get("root_job_id")?;
        let chain = match root {
            None => None,
            Some(root_job_id) => {
                let state: String = row.try_get("state")?;
                let tail_job: Option<Uuid> = row.try_get("tail_job_id")?;
                let tail = match tail_job {
                    None => None,
                    Some(job_id) => {
                        let source: String = row.try_get("tail_source_id")?;
                        let tick = tick_of(&source)
                            .ok_or_else(|| anyhow!("routing_source_id_without_tick {job_id}"))?;
                        Some(Tail {
                            job_id,
                            source_id: source,
                            tick,
                            state: row.try_get("tail_state")?,
                            output_sha256: row.try_get("tail_output_sha256")?,
                            code_digest: row.try_get("tail_code_digest")?,
                        })
                    }
                };
                Some(ChainRead {
                    root_job_id,
                    state: chain_state(&state)?,
                    refused_order_key: row.try_get("refused_order_key")?,
                    last_failure_reason: row.try_get("last_failure_reason")?,
                    missing_dead_tail: row.try_get("missing_dead_tail")?,
                    tail,
                    newest_code_digest: row.try_get("newest_code_digest")?,
                })
            }
        };
        let head = match row.try_get::<_, Option<i64>>("head_revision")? {
            Some(revision) => Some(HeadRead {
                published_job_id: row.try_get("head_published_job_id")?,
                revision,
                build_rank: row.try_get("head_build_rank")?,
                build_digest: row.try_get("head_build_digest")?,
            }),
            None => None,
        };
        let man_bytes: Option<Vec<u8>> = row.try_get("tail_manifest_body")?;
        let mut tail_manifest_schema = None;
        let mut tail_manifest_modified = None;
        let mut tail_manifest_vote_ts = None;
        let mut tail_has_manifest_modified = false;
        if let Some(bytes) = man_bytes
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            tail_manifest_schema = val
                .get("schema")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(cap_obj) = val.get("capture").and_then(serde_json::Value::as_object) {
                tail_has_manifest_modified = cap_obj.contains_key("modified");
                tail_manifest_modified =
                    cap_obj.get("modified").and_then(serde_json::Value::as_i64);
                tail_manifest_vote_ts = cap_obj.get("t").and_then(serde_json::Value::as_i64);
            }
        }
        out.push(HeadChainView {
            view: ChainView {
                zid: row.try_get("zid")?,
                chain_key: ChainKey::parse(&row.try_get::<_, String>("chain_key")?)?,
                math_tick: row.try_get("math_tick")?,
                modified: row.try_get("modified")?,
                chain,
            },
            last_vote_timestamp: row.try_get("last_vote_timestamp")?,
            head,
            chain_state_reason: row.try_get("state_reason")?,
            refused_source_id: row.try_get("refused_source_id")?,
            refused_reason: row.try_get("refused_reason")?,
            chain_age_secs: row.try_get("chain_age_secs")?,
            tail_age_secs: row.try_get("tail_age_secs")?,
            tail_manifest_schema,
            tail_manifest_modified,
            tail_manifest_vote_ts,
            tail_has_manifest_modified,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn view(tick: Option<i64>, chain: Option<ChainRead>) -> ChainView {
        ChainView {
            zid: 1,
            chain_key: ChainKey::of(b"k"),
            math_tick: tick,
            modified: Some(1),
            chain,
        }
    }

    fn chain(state: ChainState, tail: Option<(i64, &str)>, refused: Option<i64>) -> ChainRead {
        ChainRead {
            root_job_id: Uuid::from_u128(1),
            state,
            refused_order_key: refused,
            missing_dead_tail: false,
            last_failure_reason: tail
                .is_some_and(|(_, s)| s == "dead")
                .then(|| "routing_plan_refused".into()),
            tail: tail.map(|(tick, s)| Tail {
                job_id: Uuid::from_u128(2),
                source_id: format!("tick:{tick};capture:ab"),
                tick,
                state: Some(s.into()),
                output_sha256: (s == "succeeded").then(|| "ab".repeat(32)),
                code_digest: (s == "succeeded").then(|| CODE.to_owned()),
            }),
            newest_code_digest: Some(CODE.into()),
        }
    }

    fn starts(d: &Decision) -> Option<&Start> {
        match d {
            Decision::Act { start, .. } => start.as_ref(),
            Decision::NotDue(_) => None,
        }
    }

    fn ends(d: &Decision) -> Option<&End> {
        match d {
            Decision::Act { end, .. } => end.as_ref(),
            Decision::NotDue(_) => None,
        }
    }

    fn due_of(v: ChainView, code: &str) -> Due {
        match decide(&v, 1, code) {
            Decision::Act { end, start } => Due {
                view: v,
                end,
                start,
            },
            Decision::NotDue(n) => panic!("{n:?}"),
        }
    }

    #[test]
    fn a_refusal_after_an_ended_chain_is_recorded_on_it_only_when_the_tick_moved_on() {
        let root = Uuid::from_u128(1);
        let stopped = || Some(chain(ChainState::Stopped, Some((5, "cancelled")), Some(6)));
        // Moved past the newest refused tick: recorded on the stopped chain.
        let d = due_of(view(Some(7), stopped()), CODE);
        assert_eq!(
            refusal_home(&d, 7, 1, CODE),
            Some((root, ChainState::Stopped))
        );
        // The tick went down, or the code identity changed: a stopped root.
        let d = due_of(view(Some(2), stopped()), CODE);
        assert_eq!(refusal_home(&d, 2, 1, CODE), None);
        let d = due_of(view(Some(6), stopped()), OTHER);
        assert_eq!(refusal_home(&d, 6, 1, OTHER), None);
        // No chain at all: a stopped root.
        let d = due_of(view(Some(1), None), CODE);
        assert_eq!(refusal_home(&d, 1, 1, CODE), None);
        // A chain this action stops (its job lost) and that moved on: on it.
        let d = due_of(
            view(Some(6), Some(lost(ChainState::Active, SOURCE, None))),
            CODE,
        );
        assert_eq!(
            refusal_home(&d, 6, 1, CODE),
            Some((root, ChainState::Stopped))
        );
        // A chain this action supersedes: a stopped root.
        let d = due_of(
            view(
                Some(2),
                Some(chain(ChainState::Active, Some((5, "running")), None)),
            ),
            CODE,
        );
        assert_eq!(refusal_home(&d, 2, 1, CODE), None);
        // The active chain's own refusals are not this function's.
        let d = due_of(
            view(
                Some(6),
                Some(chain(ChainState::Active, Some((5, "succeeded")), None)),
            ),
            CODE,
        );
        assert_eq!(refusal_home(&d, 6, 1, CODE), None);
    }

    /// A chain whose newest job, admitted as `source`, was lost: the reason
    /// its worker recorded, if any.
    fn lost(state: ChainState, source: &str, reason: Option<&str>) -> ChainRead {
        let mut c = chain(state, Some((5, "dead")), None);
        c.last_failure_reason = reason.map(Into::into);
        c.newest_code_digest = None;
        if let Some(t) = c.tail.as_mut() {
            t.source_id = source.into();
        }
        c
    }

    const SOURCE: &str = "tick:5;capture:ab";

    #[test]
    fn a_lost_job_is_due_once_more_and_a_refused_one_is_not() {
        let reasons = std::iter::once(None).chain(LOST_REASONS.map(Some));
        for (reason, state) in reasons.flat_map(|r| {
            [
                (r, ChainState::Active),
                (r, ChainState::Stopped),
                (r, ChainState::Superseded),
            ]
        }) {
            let c = lost(state, SOURCE, reason);
            let d = decide(&view(Some(5), Some(c.clone())), 1, CODE);
            assert_eq!(starts(&d), Some(&Start::Root), "{reason:?} {state:?}");
            assert_eq!(ends(&d).is_some(), state == ChainState::Active);
            let due = due_of(view(Some(5), Some(c)), CODE);
            assert_eq!(
                again(&due, 5, 1, CODE).as_deref(),
                Some(";again:0123456789ab")
            );
            // Python wrote in between: the root is the next update's own.
            assert_eq!(again(&due, 6, 1, CODE), None);
        }
        // What the step answered, and a job the queue no longer holds.
        for reason in [
            "routing_plan_refused",
            "math_step_panicked",
            "math_step_timed_out",
            "math_finish_refused",
        ] {
            let c = lost(ChainState::Stopped, SOURCE, Some(reason));
            let d = decide(&view(Some(5), Some(c)), 1, CODE);
            assert!(matches!(d, Decision::NotDue(_)), "{reason}: {d:?}");
        }
        for state in [None, Some("cancelled"), Some("succeeded")] {
            let mut c = lost(ChainState::Stopped, SOURCE, None);
            if let Some(t) = c.tail.as_mut() {
                t.state = state.map(Into::into);
            }
            let d = decide(&view(Some(5), Some(c)), 1, CODE);
            assert!(matches!(d, Decision::NotDue(_)), "{state:?}: {d:?}");
        }
        // The stored update was refused after the loss; fewer than k updates
        // passed since the loss.
        let mut c = lost(ChainState::Stopped, SOURCE, None);
        c.refused_order_key = Some(6);
        assert!(matches!(
            decide(&view(Some(6), Some(c)), 1, CODE),
            Decision::NotDue(_)
        ));
        let c = lost(ChainState::Stopped, SOURCE, None);
        let due = due_of(view(Some(6), Some(c)), CODE);
        assert!(again(&due, 6, 3, CODE).is_some());
    }

    #[test]
    fn a_job_lost_every_time_is_repeated_once_by_each_build_and_stops() {
        let many: Vec<String> = (0..20u8)
            .map(|n| polis_queue_adapter::math::sha256_hex(&[n]))
            .collect();
        for (builds, repeats) in [
            (vec![CODE], 1),
            (vec![CODE, OTHER], 2),
            (many.iter().map(String::as_str).collect(), MAX_AGAIN),
        ] {
            let mut source = SOURCE.to_owned();
            let mut started = 0;
            // Every build looks again and again, and whatever is started is lost.
            for turn in 0..200 {
                let code = builds[turn % builds.len()];
                let v = view(Some(5), Some(lost(ChainState::Stopped, &source, None)));
                let Decision::Act { start, end: None } = decide(&v, 1, code) else {
                    continue;
                };
                assert_eq!(start, Some(Start::Root));
                started += 1;
                let mark = again(&due_of(v, code), 5, 1, code);
                source = format!("{SOURCE}{}", mark.unwrap_or_default());
                assert!(source.len() <= 256);
                assert_eq!(tick_of(&source), Some(5));
                assert_eq!(
                    split_again(&source).map(|(u, b)| (u, b.len())),
                    Some((SOURCE, started))
                );
            }
            assert_eq!(started, repeats);
        }
    }

    #[test]
    fn a_terminal_failure_stops_even_a_repeat_and_survives_queue_cleanup() {
        let repeat = format!("{SOURCE};again:{}", &CODE[..BUILD_LEN]);
        for source in [SOURCE, repeat.as_str()] {
            for code in [CODE, OTHER] {
                let mut c = lost(ChainState::Stopped, source, Some("routing_plan_refused"));
                for state in [Some("dead"), None] {
                    if let Some(tail) = &mut c.tail {
                        tail.state = state.map(Into::into);
                    }
                    for tick in [1, 5, 6] {
                        assert!(
                            matches!(
                                decide(&view(Some(tick), Some(c.clone())), 1, code),
                                Decision::NotDue(_)
                            ),
                            "{state:?} at {tick}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_source_id_that_names_no_build_after_again_is_not_read() {
        assert_eq!(split_again(SOURCE), Some((SOURCE, vec![])));
        for bad in [
            "",
            "0123456789a",
            "0123456789AB",
            "0123456789ab,",
            "0123456789ab;x",
        ] {
            assert_eq!(
                split_again(&format!("{SOURCE};again:{bad}")),
                None,
                "{bad:?}"
            );
        }
    }

    /// The names the math worker and the step record when the database went
    /// away, read from where they record them.
    #[test]
    fn the_lost_reasons_are_the_ones_recorded_for_a_database_that_went_away() {
        let worker = include_str!("../../src/jobs/math/mod.rs");
        let step = include_str!("step.rs");
        for reason in LOST_REASONS {
            let recorded = format!("StepFailure::retry(\"{reason}\")");
            assert!(
                worker.contains(&recorded) || step.contains(&recorded),
                "{reason}"
            );
        }
        // The other two a worker calls passing are the step's own.
        let passing: std::collections::BTreeSet<&str> = [worker, step]
            .iter()
            .filter_map(|s| s.split("#[cfg(test)]").next())
            .flat_map(|s| s.split("StepFailure::retry(\"").skip(1))
            .filter_map(|s| s.split('"').next())
            .collect();
        let others: Vec<&str> = passing
            .into_iter()
            .filter(|r| !LOST_REASONS.contains(r))
            .collect();
        assert_eq!(others, ["math_step_panicked", "math_step_timed_out"]);
    }

    #[test]
    fn source_ids_name_their_tick() {
        assert_eq!(tick_of("tick:41;capture:ab"), Some(41));
        assert_eq!(tick_of("tick:0;too-large:9"), Some(0));
        assert_eq!(tick_of("tick:;capture:ab"), None);
        assert_eq!(tick_of("tick:4x;capture:ab"), None);
        assert_eq!(tick_of("plan-source/1:ab"), None);
    }

    #[test]
    fn the_rule_counts_updates_and_nothing_else() {
        let ok = |s| Some(chain(ChainState::Active, Some((5, s)), None));
        // No row, an uncommitted row, no chain.
        assert_eq!(
            decide(&view(None, None), 1, CODE),
            Decision::NotDue(NotDue::NoMath)
        );
        assert_eq!(
            decide(&view(Some(-1), None), 1, CODE),
            Decision::NotDue(NotDue::Uncommitted)
        );
        assert_eq!(
            starts(&decide(&view(Some(0), None), 1, CODE)),
            Some(&Start::Root)
        );
        // Moved, unchanged, in flight.
        assert!(
            matches!(starts(&decide(&view(Some(6), ok("succeeded")), 1, CODE)), Some(Start::After(p)) if p.tick == 5)
        );
        assert_eq!(
            decide(&view(Some(5), ok("succeeded")), 1, CODE),
            Decision::NotDue(NotDue::Waiting { advanced: 0 })
        );
        assert!(matches!(
            decide(&view(Some(9), ok("queued")), 1, CODE),
            Decision::NotDue(NotDue::InFlight { .. })
        ));
        assert!(matches!(
            decide(&view(Some(9), ok("running")), 1, CODE),
            Decision::NotDue(NotDue::InFlight { .. })
        ));
        // k updates.
        assert_eq!(
            decide(&view(Some(7), ok("succeeded")), 3, CODE),
            Decision::NotDue(NotDue::Waiting { advanced: 2 })
        );
        assert!(starts(&decide(&view(Some(8), ok("succeeded")), 3, CODE)).is_some());
        // A refused tick counts as taken.
        let refused = Some(chain(ChainState::Active, Some((5, "succeeded")), Some(7)));
        assert_eq!(
            decide(&view(Some(7), refused.clone()), 1, CODE),
            Decision::NotDue(NotDue::Waiting { advanced: 0 })
        );
        assert!(starts(&decide(&view(Some(8), refused.clone()), 1, CODE)).is_some());
        // The tick went down below the refused tick: superseded.
        assert!(matches!(
            ends(&decide(&view(Some(6), refused), 1, CODE)),
            Some(End::Supersede { .. })
        ));
    }

    #[test]
    fn the_rule_ends_chains_on_stored_facts_only() {
        // A refused (dead) or cancelled newest job stops the chain; only the cancellation can restart on the next update.
        for s in ["dead", "cancelled"] {
            let d = decide(
                &view(Some(5), Some(chain(ChainState::Active, Some((5, s)), None))),
                1,
                CODE,
            );
            assert!(
                matches!(ends(&d), Some(End::Stop { reason, .. }) if reason.contains(s)),
                "{d:?}"
            );
            assert_eq!(starts(&d), None);
            let d = decide(
                &view(Some(6), Some(chain(ChainState::Active, Some((5, s)), None))),
                1,
                CODE,
            );
            assert!(matches!(ends(&d), Some(End::Stop { .. })));
            assert_eq!(starts(&d), (s == "cancelled").then_some(&Start::Root));
        }
        // The tick went down: superseded, a new root.
        let d = decide(
            &view(
                Some(2),
                Some(chain(ChainState::Active, Some((5, "running")), None)),
            ),
            1,
            CODE,
        );
        assert!(
            matches!(ends(&d), Some(End::Supersede { reason, .. }) if reason.contains("went down"))
        );
        assert_eq!(starts(&d), Some(&Start::Root));
        // A new code identity: superseded, a new root on the same tick.
        let d = decide(
            &view(
                Some(5),
                Some(chain(ChainState::Active, Some((5, "succeeded")), None)),
            ),
            1,
            OTHER,
        );
        assert!(matches!(ends(&d), Some(End::Supersede { reason, .. }) if reason.contains("code")));
        assert_eq!(starts(&d), Some(&Start::Root));
        // An explicitly superseded chain: a new root at the next update, below its tick, or on a new code identity.
        let superseded = || Some(chain(ChainState::Superseded, Some((5, "dead")), None));
        assert!(matches!(
            decide(&view(Some(5), superseded()), 1, CODE),
            Decision::NotDue(_)
        ));
        assert_eq!(
            starts(&decide(&view(Some(6), superseded()), 1, CODE)),
            Some(&Start::Root)
        );
        assert_eq!(
            starts(&decide(&view(Some(1), superseded()), 1, CODE)),
            Some(&Start::Root)
        );
        assert_eq!(
            starts(&decide(&view(Some(5), superseded()), 1, OTHER)),
            Some(&Start::Root)
        );
        // An ended chain whose refusal was its last word waits for the next update.
        let refused = Some(chain(ChainState::Stopped, Some((5, "cancelled")), Some(5)));
        assert!(matches!(
            decide(&view(Some(5), refused), 1, CODE),
            Decision::NotDue(_)
        ));
    }
}
