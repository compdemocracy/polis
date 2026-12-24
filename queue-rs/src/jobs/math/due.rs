//! When each of the three math chains (PCA, k-means, representativeness) is
//! due: the settings that list the conversations, the chain keys, one
//! read-only snapshot over stored rows, and the rule that reads it.
//!
//! What is read, for each listed conversation and kind: the Python engine's
//! `math_main` row under the served label (its `math_tick` and `modified`
//! only, never the document), the chain of the kind's key that matters (the
//! active one, else the newest that ended), that chain's newest job (the
//! admission no other admission names as previous), the job's queue state
//! (one of the five columns 000051 lets the worker read) and its result's
//! output digest; for k-means and representativeness also the newest result
//! under the active upstream chain's root, and how many upstream results lie
//! between the chain's own newest result and that one; and the active chains
//! of the same conversation and kind under another key (chains of an
//! upstream chain that was replaced).
//!
//! Chain keys: the PCA chain's key is a SHA-256 over the conversation, the
//! served label and the kind. The k-means chain's key also names the PCA
//! chain's `root_job_id`, and the representativeness chain's names the
//! k-means chain's: a new upstream chain is a new downstream key, so a new
//! downstream chain, and the old downstream chain is superseded.
//!
//! The rule (`decide`), counted in updates and never in time, over the
//! chain's source tick (PCA: `math_main.math_tick`; downstream: the order key
//! of the newest upstream result under the active upstream root):
//! - PCA with no row or `math_tick` below 0, or a downstream kind with no
//!   upstream result: not due;
//! - no chain: a root is due;
//! - an active chain whose newest job is dead or cancelled (or gone without
//!   a result): stopped with that reason, and a new root is due at the next
//!   source tick;
//! - an active chain whose newest admitted or refused tick is above the
//!   source tick: superseded, and a new root is due from that update;
//! - an active chain whose newest job has not succeeded: not due (one job in
//!   flight per chain, so a surge skips the updates in between, and the
//!   admission of the next update then seeds a PCA or k-means chain again
//!   instead of going on: `admission`);
//! - an active chain: due when the source tick is above the newest tick it
//!   admitted or refused; the job continues from the newest one, except that
//!   a PCA or k-means chain whose newest result does not carry a whole
//!   history for the comparison with Python (`observe::carried`: absent, as on
//!   a result stored before histories were carried; unreadable; or marked) is
//!   superseded instead, and a new root is due from that update, so that no
//!   job continues from a history that is not whole;
//! - a chain that ended: a new root is due when the source tick differs from
//!   the newest tick it admitted or refused; a transient capture timeout is
//!   retried at the same tick after its database-recorded backoff.
//!
//! Every lookup is by an index except one: the newest ended chain of a key
//! with no active chain (000051 indexes only active chains), read in one
//! scan per kind and only where the rule needs it. One conversation's
//! unreadable row skips that conversation for the pass, reported, never the
//! others: when a statement over the whole list fails, the conversations are
//! read again one at a time, each in a snapshot of its own, with the worker's
//! wait after each (`read_views`). A statement that runs out of its time, or
//! the server's own failure, ends that: the database is asked again later.
//!
//! The same rows give the same answer to any worker after any restart:
//! nothing is kept on a box, and a process keeps only which conversations it
//! leaves alone for a few minutes because they failed (`Pace::set_aside`).
use super::MathKind;
use super::observe::carried;
use super::pace::Pace;
use super::store::{ChainKey, ChainState};
use crate::math::canonical::canonical_json;
use crate::math::{described, of_the_database, of_the_server};
use anyhow::{Context, Result, anyhow, bail, ensure};
use postgres::{Client, IsolationLevel, Row, Transaction};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Instant;
use uuid::Uuid;

/// The version of the chain key's identity form.
pub const CHAIN_SCHEMA: &str = "polis-math.chain/1";
/// The listed conversations, comma-separated. Unset or empty: none. Never
/// every conversation.
pub const ENV_CONVERSATIONS: &str = "POLIS_JOBS_MATH_CONVERSATIONS";
/// The served math label (`math_main.math_env`) the chains read.
pub const ENV_MATH_ENV: &str = "POLIS_JOBS_MATH_ENV";
/// The largest capture accepted, in bytes of its projection's JSON text.
pub const ENV_MAX_CAPTURE_BYTES: &str = "POLIS_JOBS_MATH_MAX_CAPTURE_BYTES";
/// The most conversations a setting may list.
pub const MAX_CONVERSATIONS: usize = 1000;

/// The three math kinds, in the order of the graph: each reads the one
/// before it.
pub const KINDS: [MathKind; 3] = [MathKind::Pca, MathKind::Kmeans, MathKind::Repness];

/// The kind a math kind reads: none for PCA (it reads Python's update).
pub fn upstream_of(kind: MathKind) -> Option<MathKind> {
    match kind {
        MathKind::Kmeans => Some(MathKind::Pca),
        MathKind::Repness => Some(MathKind::Kmeans),
        MathKind::Pca | MathKind::RoutingWeights | MathKind::VoteFactors => None,
    }
}

/// What the three chains read: the queue env, the served math label, the
/// listed conversations and the capture's size limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathSettings {
    pub env: String,
    pub math_env: String,
    pub conversations: BTreeSet<i32>,
    pub max_capture_bytes: i32,
}

impl MathSettings {
    /// From the process environment (`get` reads one variable). An unset or
    /// empty list is no conversation; a non-empty list needs the label.
    pub fn from_env(env: &str, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let mut conversations = BTreeSet::new();
        let list = get(ENV_CONVERSATIONS).unwrap_or_default();
        for part in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let zid: i32 = part
                .parse()
                .with_context(|| format!("{ENV_CONVERSATIONS}: not a conversation id"))?;
            ensure!(zid > 0, "{ENV_CONVERSATIONS}: not a conversation id");
            ensure!(
                conversations.insert(zid),
                "{ENV_CONVERSATIONS}: {zid} is listed twice"
            );
        }
        ensure!(
            conversations.len() <= MAX_CONVERSATIONS,
            "{ENV_CONVERSATIONS}: more than {MAX_CONVERSATIONS} conversations"
        );
        let math_env = get(ENV_MATH_ENV).unwrap_or_default();
        ensure!(
            conversations.is_empty() || !math_env.trim().is_empty(),
            "{ENV_MATH_ENV} is required when {ENV_CONVERSATIONS} lists a conversation"
        );
        let max_capture_bytes = match get(ENV_MAX_CAPTURE_BYTES) {
            None => crate::math::capture::DEFAULT_PROJECTION_LIMIT,
            Some(s) => {
                let n: i32 = s
                    .trim()
                    .parse()
                    .with_context(|| format!("{ENV_MAX_CAPTURE_BYTES}: not a size"))?;
                ensure!(n > 0, "{ENV_MAX_CAPTURE_BYTES}: not a size");
                n
            }
        };
        Ok(Self {
            env: env.to_owned(),
            math_env: math_env.trim().to_owned(),
            conversations,
            max_capture_bytes,
        })
    }
}

/// A chain's key: SHA-256 of the canonical identity
/// `{schema, zid, math_env, kind, upstream_root}`, where `upstream_root` is
/// the root of the upstream chain the chain reads (null for PCA).
pub fn chain_key(
    zid: i32,
    math_env: &str,
    kind: MathKind,
    upstream_root: Option<Uuid>,
) -> ChainKey {
    ChainKey::of(&canonical_json(&json!({
        "schema": CHAIN_SCHEMA,
        "zid": zid,
        "math_env": math_env,
        "kind": kind.name(),
        "upstream_root": upstream_root.map(|u| u.to_string()),
    })))
}

/// The columns of a chain's newest job, for a chain row aliased `c`.
/// `tail_chain_past` is the value under the key `chain_past` in its result's
/// facts (SQL null when the key is not there), not the facts themselves.
const TAIL_COLUMNS: &str = "t.job_id AS tail_job_id, t.source_id AS tail_source_id, \
       q.state AS tail_state, tr.output_sha256 AS tail_output_sha256, \
       tr.facts->'chain_past' AS tail_chain_past, tn.job_id AS tail_next_job_id";

/// A chain's newest job, for a chain row aliased `c` (its `root_job_id` and
/// `chain_key`), found by index lookups only, never by a scan of the chain's
/// admissions: a continuation is admitted only after a job that succeeded,
/// so the newest job is the job of the chain's newest result or the one
/// admission naming that job as its previous; with no result, the root.
/// - the root's admission (primary key), whose source id names its tick;
/// - the newest result under the chain's key and root, at or above the
///   root's tick (`math_job_results_newest`): every result of a chain is at
///   or above its root's tick, so only another chain's results above it are
///   passed over (a chain superseded because Python's tick went down);
/// - the admission naming that job as previous, and the one naming the
///   newest job as previous (`UNIQUE(env, root_job_id, previous_job_id)`):
///   the second exists only when a result was deleted under a later job,
///   which is read as an error for that conversation;
/// - the newest job's queue state (primary key) and result (primary key).
///
/// A root source id whose tick is not a number is an error in the
/// statement, for that conversation alone (`read_views`). `$1` the queue env.
const TAIL_JOINS: &str = "\
LEFT JOIN public.math_job_admissions ra ON ra.env = $1::text AND ra.job_id = c.root_job_id \
LEFT JOIN LATERAL ( \
  SELECT r.job_id FROM public.math_job_results r \
  WHERE r.env = $1::text AND r.chain_key = c.chain_key AND r.root_job_id = c.root_job_id \
    AND r.order_key >= split_part(split_part(ra.source_id, ';', 1), ':', 2)::int8 \
  ORDER BY r.order_key DESC, r.job_id LIMIT 1) nr ON true \
LEFT JOIN public.math_job_admissions ns ON ns.env = $1::text \
  AND ns.root_job_id = c.root_job_id AND ns.previous_job_id = nr.job_id \
LEFT JOIN public.math_job_admissions t ON t.env = $1::text \
  AND t.job_id = COALESCE(ns.job_id, nr.job_id, ra.job_id) \
LEFT JOIN public.math_job_admissions tn ON tn.env = $1::text \
  AND tn.root_job_id = c.root_job_id AND tn.previous_job_id = t.job_id \
LEFT JOIN public.polis_queue_jobs q ON q.env = $1::text AND q.job_id = t.job_id \
LEFT JOIN public.math_job_results tr ON tr.env = $1::text AND tr.job_id = t.job_id ";

/// The due query for one kind. `$1` the queue env, `$2` `$3` `$5` `$7`
/// the conversations, their chain keys, their upstream roots and the upstream
/// chains' keys (null for PCA), one entry per chain, `$4` the served math
/// label, `$6` the kind. Plain `SELECT`s: `ACCESS SHARE` on every table.
///
/// Every lookup is by an index: the active chain of each key by
/// `math_job_chains_one_active`; its newest job as `TAIL_JOINS` says; the
/// newest upstream result by `math_job_results_newest` from the upstream
/// root's tick up; the active chains under other keys by
/// `math_job_chains_one_active` again, each with the first bytes of the
/// capture its root's source id names (the label it was admitted under). The
/// newest ended chain of a key with no active chain is read by `ENDED_SQL`,
/// only where the rule needs it.
pub fn due_sql() -> String {
    format!(
        "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[], $5::uuid[], $7::text[]) \
  AS w(zid, chain_key, upstream_root, upstream_key)) \
SELECT w.zid, w.chain_key, w.upstream_root, \
       m.math_tick::int8 AS math_tick, m.modified::int8 AS modified, \
       c.root_job_id, c.state, c.refused_order_key, c.refused_reason, \
       (extract(epoch FROM (clock_timestamp() - c.updated_at)) * 1000)::int8 AS refusal_age_ms, {TAIL_COLUMNS}, \
       u.job_id AS up_job_id, u.order_key AS up_order_key, u.output_sha256 AS up_output_sha256, \
       ua.source_id AS up_source_id, \
       (SELECT count(*) FROM public.math_job_results r \
         WHERE r.env = $1::text AND r.chain_key = w.upstream_key AND r.root_job_id = w.upstream_root \
           AND r.order_key > tr.order_key AND r.order_key < u.order_key)::int8 AS up_between, \
       ARRAY(SELECT s.root_job_id FROM public.math_job_chains s \
         WHERE s.env = $1::text AND s.zid = w.zid AND s.kind = $6::text AND s.state = 'active' \
           AND s.chain_key <> w.chain_key ORDER BY s.root_job_id) AS strays, \
       ARRAY(SELECT (SELECT substring(i.body FROM 1 FOR {HEAD_BYTES}) FROM public.math_job_inputs i \
           WHERE i.env = s.env AND i.zid = s.zid \
             AND i.digest = substring(sa.source_id FROM ';capture:([0-9a-f]{{64}})$')) \
         FROM public.math_job_chains s \
         LEFT JOIN public.math_job_admissions sa ON sa.env = s.env AND sa.job_id = s.root_job_id \
         WHERE s.env = $1::text AND s.zid = w.zid AND s.kind = $6::text AND s.state = 'active' \
           AND s.chain_key <> w.chain_key ORDER BY s.root_job_id) AS stray_heads \
FROM want w \
LEFT JOIN public.math_main m ON m.zid = w.zid AND m.math_env = $4::text \
LEFT JOIN public.math_job_chains c ON c.env = $1::text AND c.zid = w.zid AND c.kind = $6::text \
  AND c.chain_key = w.chain_key AND c.state = 'active' \
{TAIL_JOINS}\
LEFT JOIN public.math_job_admissions ura ON ura.env = $1::text AND ura.job_id = w.upstream_root \
LEFT JOIN LATERAL ( \
  SELECT r.job_id, r.order_key, r.output_sha256 FROM public.math_job_results r \
  WHERE r.env = $1::text AND r.chain_key = w.upstream_key AND r.root_job_id = w.upstream_root \
    AND r.order_key >= split_part(split_part(ura.source_id, ';', 1), ':', 2)::int8 \
  ORDER BY r.order_key DESC, r.job_id LIMIT 1) u ON true \
LEFT JOIN public.math_job_admissions ua ON ua.env = $1::text AND ua.job_id = u.job_id \
ORDER BY m.modified ASC NULLS LAST, w.zid"
    )
}

/// The newest ended chain of each listed key that has no active chain, with
/// its newest job. `$1` the queue env, `$2` `$3` the conversations and
/// their keys, `$4` the kind. 000051 has no index over chains that are not
/// active, so this reads `math_job_chains` once (one scan for all the keys
/// of a kind, never one per key); it runs only for keys with no active chain
/// whose rule reads the ended one (a source tick to compare). Its cost grows
/// with the number of chain records in the env, not with any chain's length.
pub fn ended_sql() -> String {
    format!(
        "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)), \
c AS (SELECT DISTINCT ON (c.zid, c.chain_key) \
        c.zid, c.chain_key, c.root_job_id, c.state, c.refused_order_key, c.refused_reason, c.updated_at \
      FROM public.math_job_chains c JOIN want w ON w.zid = c.zid AND w.chain_key = c.chain_key \
      WHERE c.env = $1::text AND c.kind = $4::text \
      ORDER BY c.zid, c.chain_key, c.created_at DESC, c.root_job_id DESC) \
SELECT c.zid, c.chain_key, c.root_job_id, c.state, c.refused_order_key, c.refused_reason, \
       (extract(epoch FROM (clock_timestamp() - c.updated_at)) * 1000)::int8 AS refusal_age_ms, {TAIL_COLUMNS} \
FROM c {TAIL_JOINS}"
    )
}

/// How many bytes of a stray chain's capture are read: enough for the
/// label at its start (`label_of_capture_head`).
const HEAD_BYTES: usize = 512;

/// The label (`math_env`) a stored capture was read under, from its first
/// bytes. A capture's canonical bytes begin
/// `{"caching_tick":<n>,"last_vote_timestamp":<n>,"math_env":"<label>",`
/// (keys in byte order; the capture's own test pins the form), so the label
/// is read without reading the document. None when the bytes do not begin
/// that way.
pub fn label_of_capture_head(head: &[u8]) -> Option<String> {
    fn int(b: &[u8]) -> Option<&[u8]> {
        let b = b.strip_prefix(b"-").unwrap_or(b);
        let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
        (n > 0).then(|| &b[n..])
    }
    let rest = head.strip_prefix(b"{\"caching_tick\":")?;
    let rest = int(rest)?.strip_prefix(b",\"last_vote_timestamp\":")?;
    let rest = int(rest)?.strip_prefix(b",\"math_env\":")?;
    serde_json::Deserializer::from_slice(rest)
        .into_iter::<String>()
        .next()?
        .ok()
}

/// A chain's newest job, as the due query read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tail {
    pub job_id: Uuid,
    /// The `math_tick` its source id names.
    pub tick: i64,
    /// A never-computed root recording an unread capture, not a real job.
    pub capture_timeout_placeholder: bool,
    /// Its queue state; none when the queue no longer holds it.
    pub state: Option<String>,
    /// Its result's output digest: present exactly when it succeeded.
    pub output_sha256: Option<String>,
    /// Its result carries a whole history for the comparison with Python
    /// (`carried::Stored::is_whole`); false without a result.
    pub whole_history: bool,
}

impl Tail {
    pub fn succeeded(&self) -> bool {
        self.output_sha256.is_some()
    }

    /// Dead or cancelled, gone from the queue without a result (only a
    /// finished job can be deleted, and a succeeded one keeps its result), or
    /// succeeded with its result row deleted: no job can continue from it.
    pub fn ended_without_result(&self) -> Option<&str> {
        match (self.state.as_deref(), &self.output_sha256) {
            (Some(s @ ("dead" | "cancelled")), _) => Some(s),
            (None, None) => Some("gone"),
            (Some("succeeded"), None) => Some("succeeded but its result is gone"),
            _ => None,
        }
    }
}

/// The chain of a key that matters: the active one, else the newest ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRead {
    pub root_job_id: Uuid,
    pub state: ChainState,
    pub refused_order_key: Option<i64>,
    pub refused_reason: Option<String>,
    pub retry_ready: bool,
    pub tail: Option<Tail>,
}

impl ChainRead {
    /// A real admission consumes a deferred capture even if the job later
    /// fails. Only an unread placeholder can retry an already admitted tick.
    pub fn pending_capture_retry(&self) -> bool {
        retry_attempt(self.refused_reason.as_deref()).is_some()
            && self.refused_order_key.is_some_and(|tick| {
                self.tail
                    .as_ref()
                    .is_none_or(|tail| tail.tick < tick || tail.capture_timeout_placeholder)
            })
    }
}

/// A timeout is deferred, not a judgment of the document. The existing
/// chain record holds the count and database timestamp, including before a
/// first real job exists. Older timeout refusals use the same recovery path.
pub fn retry_attempt(reason: Option<&str>) -> Option<u32> {
    match reason? {
        "capture_unreadable: SQLSTATE 57014" | "row_order_unreadable: SQLSTATE 57014" => Some(1),
        r => r
            .strip_prefix("capture_retry: SQLSTATE 57014; attempt:")?
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0),
    }
}

/// One minute first, doubling to a maximum of fifteen minutes. A new
/// source update cannot bypass an outstanding delay on the same chain.
pub fn retry_seconds(attempt: u32) -> i32 {
    60_i32
        .saturating_mul(1_i32 << attempt.saturating_sub(1).min(4))
        .min(900)
}

/// The newest result under the active upstream chain's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub root_job_id: Uuid,
    pub job_id: Uuid,
    pub order_key: i64,
    pub output_sha256: String,
    /// The upstream job's source id: the update all three steps share.
    pub source_id: String,
    /// Upstream results between this chain's newest result and this one.
    pub between: i64,
}

/// What the due query read for one conversation and kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub kind: MathKind,
    pub zid: i32,
    pub chain_key: ChainKey,
    /// The stored `math_tick` under the served label; none without a row.
    pub math_tick: Option<i64>,
    /// The row's `modified`: the order of waiting updates.
    pub modified: Option<i64>,
    pub chain: Option<ChainRead>,
    /// Downstream kinds: the active upstream chain's root.
    pub upstream_root: Option<Uuid>,
    /// Downstream kinds: the newest result under that root.
    pub upstream: Option<Upstream>,
    /// Active chains of this conversation and kind under another key.
    pub strays: Vec<Uuid>,
}

impl View {
    /// The tick the chain follows: Python's for PCA, the upstream chain's
    /// newest result's for the others.
    pub fn source_tick(&self) -> Option<i64> {
        match upstream_of(self.kind) {
            None => self.math_tick,
            Some(_) => self.upstream.as_ref().map(|u| u.order_key),
        }
    }
}

/// Why a chain is not due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotDue {
    NoMath,
    Uncommitted,
    /// No result under the active upstream chain yet.
    NoUpstream,
    InFlight {
        job_id: Uuid,
    },
    Waiting,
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
    /// The source tick went down below its newest tick.
    Supersede {
        root_job_id: Uuid,
        tail_job_id: Uuid,
        reason: String,
    },
    /// A downstream chain of an upstream chain that was replaced.
    Replaced { root_job_id: Uuid, reason: String },
}

/// The job the next one continues from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Previous {
    pub root_job_id: Uuid,
    pub job_id: Uuid,
    pub tick: i64,
    pub output_sha256: String,
}

/// What admission is to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// A new chain, from the seed.
    Root,
    /// The next job of the active chain.
    After(Previous),
}

/// What the rule says for one chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    NotDue(NotDue),
    /// End chains, start a job, or both (ends first).
    Act {
        ends: Vec<End>,
        start: Option<Start>,
    },
}

/// A chain the rule acts on, with what the due query read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub view: View,
    pub ends: Vec<End>,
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

/// The capture digest a source id names: `...;capture:<sha256>`.
pub fn capture_of(source_id: &str) -> Option<&str> {
    let (_, digest) = source_id.split_once(";capture:")?;
    (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digest)
}

fn chain_state(name: &str) -> Result<ChainState> {
    Ok(match name {
        "active" => ChainState::Active,
        "stopped" => ChainState::Stopped,
        "superseded" => ChainState::Superseded,
        _ => return Err(anyhow!("math_chain_state {name}")),
    })
}

/// A conversation whose chains could not be read this pass, the kind, and
/// why. It is skipped this pass and read again on the next.
pub type Failure = (MathKind, i32, String);

/// One listed chain to read: (zid, chain key, upstream root, upstream key).
type Wanted = (i32, ChainKey, Option<Uuid>, Option<ChainKey>);

/// Records a conversation skipped this pass; the program logs it once, not
/// every pass.
fn skipped(failed: &mut Vec<Failure>, kind: MathKind, zid: i32, e: &anyhow::Error) {
    failed.push((kind, zid, described(e)));
}

/// One conversation and kind, as the log names it and `Pace` sets it aside.
pub fn about(kind: MathKind, zid: i32) -> String {
    format!("{} for conversation {zid}", kind.name())
}

/// A chain and its newest job from a row of `due_sql` or `ended_sql`.
fn chain_read(row: &Row) -> Result<Option<ChainRead>> {
    let Some(root_job_id) = row.try_get::<_, Option<Uuid>>("root_job_id")? else {
        return Ok(None);
    };
    if let Some(next) = row.try_get::<_, Option<Uuid>>("tail_next_job_id")? {
        return Err(anyhow!(
            "math_chain_job_after_a_missing_result: chain {root_job_id}, job {next}"
        ));
    }
    let tail = match row.try_get::<_, Option<Uuid>>("tail_job_id")? {
        None => None,
        Some(job_id) => {
            let source: String = row.try_get("tail_source_id")?;
            Some(Tail {
                job_id,
                tick: tick_of(&source)
                    .ok_or_else(|| anyhow!("math_source_id_without_tick {job_id}"))?,
                capture_timeout_placeholder: source
                    .split_once(';')
                    .is_some_and(|(_, rest)| rest == "unread:57014"),
                state: row.try_get("tail_state")?,
                output_sha256: row.try_get("tail_output_sha256")?,
                whole_history: carried::Stored::of_value(
                    row.try_get::<_, Option<Value>>("tail_chain_past")?.as_ref(),
                )
                .is_whole(),
            })
        }
    };
    let refused_reason: Option<String> = row.try_get("refused_reason")?;
    let age_ms: i64 = row.try_get("refusal_age_ms")?;
    let retry_ready = retry_attempt(refused_reason.as_deref())
        .is_some_and(|n| age_ms >= i64::from(retry_seconds(n)) * 1000);
    Ok(Some(ChainRead {
        root_job_id,
        state: chain_state(&row.try_get::<_, String>("state")?)?,
        refused_order_key: row.try_get("refused_order_key")?,
        refused_reason,
        retry_ready,
        tail,
    }))
}

/// One row of `due_sql`. Of the active chains under other keys, only those
/// admitted under the served label are strays: another label's chains (a
/// worker of another configuration on the same queue env) are left alone,
/// and so is a chain whose label cannot be read (its capture is gone).
fn view_of(row: &Row, kind: MathKind, math_env: &str) -> Result<View> {
    let upstream_root: Option<Uuid> = row.try_get("upstream_root")?;
    let upstream = match (upstream_root, row.try_get::<_, Option<Uuid>>("up_job_id")?) {
        (Some(root_job_id), Some(job_id)) => Some(Upstream {
            root_job_id,
            job_id,
            order_key: row.try_get("up_order_key")?,
            output_sha256: row.try_get("up_output_sha256")?,
            source_id: row
                .try_get::<_, Option<String>>("up_source_id")?
                .ok_or_else(|| anyhow!("math_upstream_without_admission {job_id}"))?,
            between: row.try_get("up_between")?,
        }),
        _ => None,
    };
    let strays: Vec<Uuid> = row.try_get("strays")?;
    let heads: Vec<Option<Vec<u8>>> = row.try_get("stray_heads")?;
    ensure!(strays.len() == heads.len(), "math_stray_heads");
    let strays = strays
        .into_iter()
        .zip(heads)
        .filter(|(_, head)| {
            head.as_deref().and_then(label_of_capture_head).as_deref() == Some(math_env)
        })
        .map(|(root, _)| root)
        .collect();
    Ok(View {
        kind,
        zid: row.try_get("zid")?,
        chain_key: ChainKey::parse(&row.try_get::<_, String>("chain_key")?)?,
        math_tick: row.try_get("math_tick")?,
        modified: row.try_get("modified")?,
        chain: chain_read(row)?,
        upstream_root,
        upstream,
        strays,
    })
}

/// One row of `ended_sql`: its (conversation, key) and chain.
fn ended_row(row: &Row) -> Result<((i32, String), Option<ChainRead>)> {
    let zid: i32 = row.try_get("zid")?;
    let key = ChainKey::parse(&row.try_get::<_, String>("chain_key")?)?;
    Ok(((zid, key.as_str().to_owned()), chain_read(row)?))
}

/// One kind's views. A conversation whose rows cannot be decoded is recorded
/// in `failed` and has no view; a statement that fails is the caller's.
fn read_kind(
    tx: &mut Transaction<'_>,
    settings: &MathSettings,
    kind: MathKind,
    wanted: &[Wanted],
    failed: &mut Vec<Failure>,
) -> Result<Vec<View>> {
    if wanted.is_empty() {
        return Ok(vec![]);
    }
    let zids: Vec<i32> = wanted.iter().map(|w| w.0).collect();
    let keys: Vec<String> = wanted.iter().map(|w| w.1.as_str().to_owned()).collect();
    let roots: Vec<Option<Uuid>> = wanted.iter().map(|w| w.2).collect();
    let up_keys: Vec<Option<String>> = wanted
        .iter()
        .map(|w| w.3.as_ref().map(|k| k.as_str().to_owned()))
        .collect();
    let rows = tx.query(
        due_sql().as_str(),
        &[
            &settings.env,
            &zids,
            &keys,
            &settings.math_env,
            &roots,
            &kind.name(),
            &up_keys,
        ],
    )?;
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        match view_of(&row, kind, &settings.math_env) {
            Ok(v) => views.push(v),
            Err(e) => skipped(failed, kind, row.try_get("zid").unwrap_or_default(), &e),
        }
    }
    // The newest ended chain, where there is no active one and the rule
    // compares it with a source tick.
    let (zids, keys): (Vec<i32>, Vec<String>) = views
        .iter()
        .filter(|v| v.chain.is_none() && v.source_tick().is_some_and(|t| t >= 0))
        .map(|v| (v.zid, v.chain_key.as_str().to_owned()))
        .unzip();
    let before = failed.len();
    let rows = if zids.is_empty() {
        vec![]
    } else {
        tx.query(
            ended_sql().as_str(),
            &[&settings.env, &zids, &keys, &kind.name()],
        )?
    };
    let mut ended = std::collections::BTreeMap::new();
    for row in rows {
        match ended_row(&row) {
            Ok((k, chain)) => {
                ended.insert(k, chain);
            }
            Err(e) => skipped(failed, kind, row.try_get("zid").unwrap_or_default(), &e),
        }
    }
    let unread: BTreeSet<i32> = failed[before..].iter().map(|f| f.1).collect();
    views.retain(|v| !(v.chain.is_none() && unread.contains(&v.zid)));
    for v in &mut views {
        if v.chain.is_none() {
            v.chain = ended
                .remove(&(v.zid, v.chain_key.as_str().to_owned()))
                .flatten();
        }
    }
    Ok(views)
}

/// The active root of each view's chain, by conversation.
fn active_roots(views: &[View]) -> Vec<(i32, Uuid, ChainKey)> {
    views
        .iter()
        .filter_map(|v| {
            let c = v.chain.as_ref()?;
            (c.state == ChainState::Active).then(|| (v.zid, c.root_job_id, v.chain_key.clone()))
        })
        .collect()
}

/// What one due read found: the views, and the conversations skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Read {
    pub views: Vec<View>,
    pub failed: Vec<Failure>,
    /// The statement over the whole list ran out of its time and each
    /// conversation alone did not: the database is slow, by SQLSTATE.
    pub slow: Option<String>,
}

/// Reads the given conversations' three chains in one read-only snapshot
/// (REPEATABLE READ, statement timeout 2 s, lock timeout 1 s) on the worker's
/// own connection, committed before anything is acted on. A downstream kind is
/// read only where its upstream chain is active; what `pace` has set aside is
/// not read. The statement that failed, if one did, with its kind: `read`
/// then holds the kinds before it.
fn snapshot(
    db: &mut Client,
    settings: &MathSettings,
    zids: &[i32],
    pace: &Pace,
    read: &mut Read,
) -> Result<Option<(MathKind, anyhow::Error)>> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    tx.batch_execute(
        "SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'; \
         SET LOCAL idle_in_transaction_session_timeout='2s'",
    )?;
    let env = settings.math_env.as_str();
    let mut wanted: Vec<Wanted> = zids
        .iter()
        .map(|&zid| (zid, chain_key(zid, env, MathKind::Pca, None), None, None))
        .collect();
    for (i, kind) in KINDS.into_iter().enumerate() {
        wanted.retain(|w| !pace.is_aside(&about(kind, w.0)));
        let views = match read_kind(&mut tx, settings, kind, &wanted, &mut read.failed) {
            Ok(views) => views,
            Err(e) => return Ok(Some((kind, e))),
        };
        if let Some(&below) = KINDS.get(i + 1) {
            wanted = active_roots(&views)
                .into_iter()
                .map(|(zid, root, up_key)| {
                    let key = chain_key(zid, env, below, Some(root));
                    (zid, key, Some(root), Some(up_key))
                })
                .collect();
        }
        read.views.extend(views);
    }
    tx.commit()?;
    Ok(None)
}

/// Reads every listed conversation's three chains (`snapshot`), and waits
/// after it as `pace` says, with no transaction open.
///
/// When a statement over the whole list fails, the conversations are read
/// again one at a time, with the wait after each, so that one unreadable row
/// is that conversation's only (`Read::failed`). That stops, with an error, at
/// the first that meets the database's own failure (`of_the_database`: a
/// statement that ran out of its time, a lost connection), or once the pass
/// has used its database time (`Pace::pass_is_over`): whatever the length of
/// the list, a slow database is asked twice, not once for each conversation.
/// The conversation whose statement ran out of its time is set aside, so the
/// next pass reads the others without it.
pub fn read_views(db: &mut Client, settings: &MathSettings, pace: &mut Pace) -> Result<Read> {
    let all: Vec<i32> = settings.conversations.iter().copied().collect();
    let mut read = Read::default();
    if all.is_empty() {
        return Ok(read);
    }
    let started = Instant::now();
    let ran = snapshot(db, settings, &all, pace, &mut read);
    let go_on = pace.after(started.elapsed());
    let Some((_, first)) = ran? else {
        return Ok(read);
    };
    if of_the_server(&first).is_some() {
        return Err(first);
    }
    let mut read = Read {
        slow: of_the_database(&first),
        ..Read::default()
    };
    if !go_on {
        return Ok(read);
    }
    for (n, &zid) in all.iter().enumerate() {
        if pace.pass_is_over() {
            bail!(
                "math_due_slow: the pass used its database time after {n} of {} conversations \
                 read one at a time",
                all.len()
            );
        }
        let started = Instant::now();
        let ran = snapshot(db, settings, &[zid], pace, &mut read);
        let go_on = pace.after(started.elapsed());
        if let Some((kind, e)) = ran? {
            if of_the_database(&e).is_some() {
                if of_the_server(&e).is_none() {
                    pace.set_aside(about(kind, zid), described(&e));
                }
                return Err(e);
            }
            skipped(&mut read.failed, kind, zid, &e);
        }
        if !go_on {
            break;
        }
    }
    Ok(read)
}

/// What is due, and the conversations skipped this pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DueRead {
    pub due: Vec<Due>,
    pub failed: Vec<Failure>,
    /// As `Read::slow`.
    pub slow: Option<String>,
}

/// The due query and the rule: every chain to be ended or started, oldest
/// waiting update first (`math_main.modified`), PCA before k-means before
/// representativeness within one conversation.
pub fn due(db: &mut Client, settings: &MathSettings) -> Result<DueRead> {
    due_paced(db, settings, &mut Pace::none())
}

/// `due`, waiting as `pace` says (`read_views`). A conversation that could
/// not be read is set aside; one that was, and has nothing to do, is well.
pub fn due_paced(db: &mut Client, settings: &MathSettings, pace: &mut Pace) -> Result<DueRead> {
    let read = read_views(db, settings, pace)?;
    for (kind, zid, why) in &read.failed {
        pace.set_aside(about(*kind, *zid), why.clone());
    }
    let mut due: Vec<Due> = vec![];
    for view in read.views {
        match decide(&view) {
            Decision::NotDue(_) => pace.is_well(&about(view.kind, view.zid)),
            Decision::Act { ends, start } => due.push(Due { view, ends, start }),
        }
    }
    due.sort_by_key(|d| (d.view.modified.is_none(), d.view.modified, d.view.zid));
    Ok(DueRead {
        due,
        failed: read.failed,
        slow: read.slow,
    })
}

fn newest(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, None) => a,
        (None, b) => b,
    }
}

/// The rule, over what the due query read.
pub fn decide(view: &View) -> Decision {
    let ends: Vec<End> = view
        .strays
        .iter()
        .map(|root| End::Replaced {
            root_job_id: *root,
            reason: "its upstream chain was replaced".into(),
        })
        .collect();
    let (mut own_ends, start) = match decide_own(view) {
        Ok(act) => act,
        Err(not_due) if ends.is_empty() => return Decision::NotDue(not_due),
        Err(_) => (vec![], None),
    };
    let mut all = ends;
    all.append(&mut own_ends);
    if all.is_empty() && start.is_none() {
        return Decision::NotDue(NotDue::Waiting);
    }
    Decision::Act { ends: all, start }
}

type Act = (Vec<End>, Option<Start>);

fn decide_own(view: &View) -> std::result::Result<Act, NotDue> {
    let tick = match (upstream_of(view.kind), view.math_tick) {
        (None, None) => return Err(NotDue::NoMath),
        (None, Some(t)) if t < 0 => return Err(NotDue::Uncommitted),
        (None, Some(t)) => t,
        (Some(_), _) => view.source_tick().ok_or(NotDue::NoUpstream)?,
    };
    let Some(chain) = &view.chain else {
        return Ok((vec![], Some(Start::Root)));
    };
    let retry = retry_attempt(chain.refused_reason.as_deref()).is_some();
    let pending_retry = chain.pending_capture_retry();
    if pending_retry && !chain.retry_ready {
        return Err(NotDue::Waiting);
    }
    let base = newest(
        chain.tail.as_ref().map(|t| t.tick),
        (!retry).then_some(chain.refused_order_key).flatten(),
    );
    if chain.state != ChainState::Active {
        return if pending_retry || base.is_none_or(|b| tick != b) {
            Ok((vec![], Some(Start::Root)))
        } else {
            Err(NotDue::Waiting)
        };
    }
    let Some(tail) = &chain.tail else {
        return Err(NotDue::Broken(format!(
            "active chain {} has no job",
            chain.root_job_id
        )));
    };
    let base = base.unwrap_or(tail.tick);
    let root = chain.root_job_id;
    if let Some(how) = tail.ended_without_result() {
        let end = End::Stop {
            root_job_id: root,
            tail_job_id: tail.job_id,
            reason: format!("job {} is {how}", tail.job_id),
        };
        return Ok((vec![end], (tick != base).then_some(Start::Root)));
    }
    if tick < base {
        let end = End::Supersede {
            root_job_id: root,
            tail_job_id: tail.job_id,
            reason: format!("math_tick went down from {base} to {tick}"),
        };
        return Ok((vec![end], Some(Start::Root)));
    }
    let Some(output_sha256) = tail.output_sha256.clone() else {
        return Err(NotDue::InFlight {
            job_id: tail.job_id,
        });
    };
    if tick > base {
        if matches!(view.kind, MathKind::Pca | MathKind::Kmeans) && !tail.whole_history {
            // Continue only from a whole history: seeded again instead, by
            // the path a source tick that went down takes.
            let end = End::Supersede {
                root_job_id: root,
                tail_job_id: tail.job_id,
                reason: format!(
                    "job {} result carries no whole history for the comparison",
                    tail.job_id
                ),
            };
            return Ok((vec![end], Some(Start::Root)));
        }
        return Ok((
            vec![],
            Some(Start::After(Previous {
                root_job_id: root,
                job_id: tail.job_id,
                tick: tail.tick,
                output_sha256,
            })),
        ));
    }
    Err(NotDue::Waiting)
}

/// Where a refused update that would have started a new root is recorded:
/// on the ended chain the due query read (or the one this action stops),
/// when that chain is due again only because the tick moved past the newest
/// tick it admitted or refused, or when an already-ended chain is retrying a
/// pending capture timeout at or above what its tail allows. None when there
/// is no chain, the tick went down, or this action supersedes it: a new
/// stopped root records the refusal then, once per such event.
pub fn refusal_home(due: &Due, tick: i64) -> Option<(Uuid, ChainState)> {
    let chain = due.view.chain.as_ref()?;
    let own_end = due.ends.iter().find(|e| !matches!(e, End::Replaced { .. }));
    let state = match (own_end, chain.state) {
        (Some(End::Stop { .. }), _) => ChainState::Stopped,
        (Some(_), _) | (None, ChainState::Active) => return None,
        (None, ended) => ended,
    };
    let base = newest(chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key)?;
    let retry_fits = own_end.is_none()
        && chain.pending_capture_retry()
        && chain.retry_ready
        && chain.tail.as_ref().is_none_or(|tail| {
            tail.tick < tick || (tail.capture_timeout_placeholder && tail.tick <= tick)
        });
    (tick > base || retry_fits).then_some((chain.root_job_id, state))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn view(kind: MathKind, tick: Option<i64>, chain: Option<ChainRead>) -> View {
        View {
            kind,
            zid: 1,
            chain_key: chain_key(1, "prod", kind, None),
            math_tick: tick,
            modified: Some(1),
            chain,
            upstream_root: None,
            upstream: None,
            strays: vec![],
        }
    }

    fn chain(
        state: ChainState,
        tail: Option<(i64, Option<&str>)>,
        refused: Option<i64>,
    ) -> ChainRead {
        ChainRead {
            root_job_id: Uuid::from_u128(1),
            state,
            refused_order_key: refused,
            refused_reason: None,
            retry_ready: false,
            tail: tail.map(|(tick, s)| Tail {
                job_id: Uuid::from_u128(2),
                tick,
                capture_timeout_placeholder: false,
                state: s.map(str::to_owned),
                output_sha256: (s == Some("succeeded")).then(|| "ab".repeat(32)),
                whole_history: s == Some("succeeded"),
            }),
        }
    }

    fn start(d: &Decision) -> Option<&Start> {
        match d {
            Decision::Act { start, .. } => start.as_ref(),
            Decision::NotDue(_) => None,
        }
    }

    fn ends(d: &Decision) -> &[End] {
        match d {
            Decision::Act { ends, .. } => ends,
            Decision::NotDue(_) => &[],
        }
    }

    #[test]
    fn chain_keys_name_the_conversation_label_kind_and_upstream_root() {
        let a = chain_key(1, "prod", MathKind::Pca, None);
        assert_eq!(a, chain_key(1, "prod", MathKind::Pca, None));
        assert_ne!(a, chain_key(2, "prod", MathKind::Pca, None));
        assert_ne!(a, chain_key(1, "other", MathKind::Pca, None));
        let r1 = Some(Uuid::from_u128(7));
        let r2 = Some(Uuid::from_u128(8));
        let k1 = chain_key(1, "prod", MathKind::Kmeans, r1);
        assert_ne!(k1, chain_key(1, "prod", MathKind::Kmeans, r2));
        assert_ne!(k1, chain_key(1, "prod", MathKind::Repness, r1));
        assert_eq!(upstream_of(MathKind::Kmeans), Some(MathKind::Pca));
        assert_eq!(upstream_of(MathKind::Repness), Some(MathKind::Kmeans));
        assert_eq!(upstream_of(MathKind::Pca), None);
    }

    #[test]
    fn source_ids_name_their_tick_and_capture() {
        let d = "ab".repeat(32);
        let s = format!("tick:41;capture:{d}");
        assert_eq!(tick_of(&s), Some(41));
        assert_eq!(capture_of(&s), Some(d.as_str()));
        assert_eq!(tick_of("tick:;capture:ab"), None);
        assert_eq!(capture_of("tick:4;capture:ab"), None);
        assert_eq!(capture_of("tick:4;too-large:9"), None);
    }

    #[test]
    fn settings_list_conversations_and_never_default_to_all() {
        let none = MathSettings::from_env("test", |_| None).unwrap();
        assert!(none.conversations.is_empty());
        let empty =
            MathSettings::from_env("test", |k| (k == ENV_CONVERSATIONS).then(String::new)).unwrap();
        assert!(empty.conversations.is_empty());
        let get = |k: &str| match k {
            ENV_CONVERSATIONS => Some(" 3, 1,2".to_owned()),
            ENV_MATH_ENV => Some("prod".to_owned()),
            _ => None,
        };
        let s = MathSettings::from_env("test", get).unwrap();
        assert_eq!(
            s.conversations.into_iter().collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(s.math_env, "prod");
        assert!(
            MathSettings::from_env("test", |k| (k == ENV_CONVERSATIONS).then(|| "1".to_owned()))
                .is_err()
        );
        for bad in ["1,1", "0", "x", "-2"] {
            let get = |k: &str| match k {
                ENV_CONVERSATIONS => Some(bad.to_owned()),
                ENV_MATH_ENV => Some("prod".to_owned()),
                _ => None,
            };
            assert!(MathSettings::from_env("test", get).is_err(), "{bad}");
        }
    }

    #[test]
    fn pca_follows_pythons_tick_one_job_in_flight() {
        let ok = |s| Some(chain(ChainState::Active, Some((5, Some(s))), None));
        assert_eq!(
            decide(&view(MathKind::Pca, None, None)),
            Decision::NotDue(NotDue::NoMath)
        );
        assert_eq!(
            decide(&view(MathKind::Pca, Some(-1), None)),
            Decision::NotDue(NotDue::Uncommitted)
        );
        assert_eq!(
            start(&decide(&view(MathKind::Pca, Some(0), None))),
            Some(&Start::Root)
        );
        assert!(matches!(
            start(&decide(&view(MathKind::Pca, Some(9), ok("succeeded")))),
            Some(Start::After(p)) if p.tick == 5
        ));
        assert_eq!(
            decide(&view(MathKind::Pca, Some(5), ok("succeeded"))),
            Decision::NotDue(NotDue::Waiting)
        );
        for s in ["queued", "running", "retry_wait"] {
            assert!(matches!(
                decide(&view(MathKind::Pca, Some(9), ok(s))),
                Decision::NotDue(NotDue::InFlight { .. })
            ));
        }
        // A refused tick counts as taken: due only above both.
        let refused = Some(chain(
            ChainState::Active,
            Some((5, Some("succeeded"))),
            Some(7),
        ));
        assert_eq!(
            decide(&view(MathKind::Pca, Some(7), refused.clone())),
            Decision::NotDue(NotDue::Waiting)
        );
        assert!(start(&decide(&view(MathKind::Pca, Some(8), refused))).is_some());
    }

    #[test]
    fn a_dead_or_cancelled_job_stops_and_a_lower_tick_supersedes() {
        for s in [Some("dead"), Some("cancelled"), None] {
            let c = || Some(chain(ChainState::Active, Some((5, s)), None));
            let d = decide(&view(MathKind::Pca, Some(5), c()));
            assert!(matches!(ends(&d), [End::Stop { .. }]), "{d:?}");
            assert_eq!(start(&d), None);
            let d = decide(&view(MathKind::Pca, Some(6), c()));
            assert!(matches!(ends(&d), [End::Stop { .. }]));
            assert_eq!(start(&d), Some(&Start::Root));
        }
        let d = decide(&view(
            MathKind::Pca,
            Some(2),
            Some(chain(ChainState::Active, Some((5, Some("running"))), None)),
        ));
        assert!(
            matches!(ends(&d), [End::Supersede { reason, .. }] if reason.contains("went down"))
        );
        assert_eq!(start(&d), Some(&Start::Root));
        // An ended chain: a new root at any other tick.
        let stopped = || Some(chain(ChainState::Stopped, Some((5, Some("dead"))), None));
        assert_eq!(
            decide(&view(MathKind::Pca, Some(5), stopped())),
            Decision::NotDue(NotDue::Waiting)
        );
        assert_eq!(
            start(&decide(&view(MathKind::Pca, Some(6), stopped()))),
            Some(&Start::Root)
        );
        assert_eq!(
            start(&decide(&view(MathKind::Pca, Some(1), stopped()))),
            Some(&Start::Root)
        );
    }

    #[test]
    fn downstream_follows_the_newest_upstream_result_and_replaces_strays() {
        let up = |order_key| Upstream {
            root_job_id: Uuid::from_u128(9),
            job_id: Uuid::from_u128(10),
            order_key,
            output_sha256: "cd".repeat(32),
            source_id: format!("tick:{order_key};capture:{}", "ef".repeat(32)),
            between: 0,
        };
        let mut v = view(MathKind::Kmeans, Some(99), None);
        assert_eq!(decide(&v), Decision::NotDue(NotDue::NoUpstream));
        v.upstream = Some(up(3));
        assert_eq!(start(&decide(&v)), Some(&Start::Root));
        v.chain = Some(chain(
            ChainState::Active,
            Some((3, Some("succeeded"))),
            None,
        ));
        assert_eq!(decide(&v), Decision::NotDue(NotDue::Waiting));
        v.upstream = Some(up(4));
        assert!(matches!(start(&decide(&v)), Some(Start::After(p)) if p.tick == 3));
        v.chain = Some(chain(ChainState::Active, Some((3, Some("running"))), None));
        assert!(matches!(
            decide(&v),
            Decision::NotDue(NotDue::InFlight { .. })
        ));
        // A stray chain of a replaced upstream is ended even when nothing starts.
        v.strays = vec![Uuid::from_u128(77)];
        let d = decide(&v);
        assert!(
            matches!(ends(&d), [End::Replaced { root_job_id, .. }] if *root_job_id == Uuid::from_u128(77))
        );
        assert_eq!(start(&d), None);
    }

    #[test]
    fn a_refusal_after_an_ended_chain_is_recorded_on_it_only_when_the_tick_moved_on() {
        let due_of = |v: View| match decide(&v) {
            Decision::Act { ends, start } => Due {
                view: v,
                ends,
                start,
            },
            Decision::NotDue(n) => panic!("{n:?}"),
        };
        let stopped = || Some(chain(ChainState::Stopped, Some((5, Some("dead"))), Some(6)));
        let d = due_of(view(MathKind::Pca, Some(7), stopped()));
        assert_eq!(
            refusal_home(&d, 7),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );
        let d = due_of(view(MathKind::Pca, Some(2), stopped()));
        assert_eq!(refusal_home(&d, 2), None);
        let d = due_of(view(MathKind::Pca, Some(1), None));
        assert_eq!(refusal_home(&d, 1), None);
        let d = due_of(view(
            MathKind::Pca,
            Some(6),
            Some(chain(ChainState::Active, Some((5, Some("dead"))), None)),
        ));
        assert_eq!(
            refusal_home(&d, 6),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );
        let d = due_of(view(
            MathKind::Pca,
            Some(2),
            Some(chain(ChainState::Active, Some((5, Some("running"))), None)),
        ));
        assert_eq!(refusal_home(&d, 2), None);
    }

    #[test]
    fn refusal_home_never_writes_a_lower_tick_onto_a_stopped_chain_with_a_retry_marker() {
        let due_of = |v: View| match decide(&v) {
            Decision::Act { ends, start } => Due {
                view: v,
                ends,
                start,
            },
            Decision::NotDue(n) => panic!("{n:?}"),
        };
        // Stopped chain with a consumed retry marker (refused_order_key == tail.tick).
        let mut consumed = chain(ChainState::Stopped, Some((11, Some("dead"))), Some(11));
        consumed.refused_reason = Some("capture_retry: SQLSTATE 57014; attempt:1".into());
        consumed.retry_ready = true;
        assert!(!consumed.pending_capture_retry());
        let d = due_of(view(MathKind::Pca, Some(10), Some(consumed.clone())));
        assert_eq!(refusal_home(&d, 10), None);
        assert_eq!(
            decide(&view(MathKind::Pca, Some(11), Some(consumed.clone()))),
            Decision::NotDue(NotDue::Waiting)
        );
        let d = due_of(view(MathKind::Pca, Some(12), Some(consumed)));
        assert_eq!(
            refusal_home(&d, 12),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );

        // Stopped chain with an unconsumed pending retry (refused_order_key > tail.tick).
        let mut pending = chain(ChainState::Stopped, Some((11, Some("dead"))), Some(12));
        pending.refused_reason = Some("capture_retry: SQLSTATE 57014; attempt:1".into());
        pending.retry_ready = true;
        assert!(pending.pending_capture_retry());
        let d = due_of(view(MathKind::Pca, Some(10), Some(pending.clone())));
        assert_eq!(refusal_home(&d, 10), None);
        let d = due_of(view(MathKind::Pca, Some(11), Some(pending.clone())));
        assert_eq!(refusal_home(&d, 11), None);
        let d = due_of(view(MathKind::Pca, Some(12), Some(pending.clone())));
        assert_eq!(
            refusal_home(&d, 12),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );
        let d = due_of(view(MathKind::Pca, Some(13), Some(pending)));
        assert_eq!(
            refusal_home(&d, 13),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );

        // Active chain stopped by this action with a consumed retry marker.
        let mut active_dead = chain(ChainState::Active, Some((11, Some("dead"))), Some(11));
        active_dead.refused_reason = Some("capture_retry: SQLSTATE 57014; attempt:1".into());
        active_dead.retry_ready = true;
        let d = due_of(view(MathKind::Pca, Some(10), Some(active_dead.clone())));
        assert_eq!(refusal_home(&d, 10), None);
        let d = due_of(view(MathKind::Pca, Some(12), Some(active_dead)));
        assert_eq!(
            refusal_home(&d, 12),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );

        // Timeout placeholder chain: same or higher tick reuses it, lower tick starts a new one.
        let mut placeholder = chain(ChainState::Stopped, Some((10, Some("cancelled"))), Some(10));
        placeholder
            .tail
            .as_mut()
            .unwrap()
            .capture_timeout_placeholder = true;
        placeholder.refused_reason = Some("capture_retry: SQLSTATE 57014; attempt:1".into());
        placeholder.retry_ready = true;
        assert!(placeholder.pending_capture_retry());
        let d = due_of(view(MathKind::Pca, Some(9), Some(placeholder.clone())));
        assert_eq!(refusal_home(&d, 9), None);
        let d = due_of(view(MathKind::Pca, Some(10), Some(placeholder.clone())));
        assert_eq!(
            refusal_home(&d, 10),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );
        let d = due_of(view(MathKind::Pca, Some(11), Some(placeholder)));
        assert_eq!(
            refusal_home(&d, 11),
            Some((Uuid::from_u128(1), ChainState::Stopped))
        );
    }
    #[test]
    fn a_succeeded_job_whose_result_is_gone_stops_its_chain() {
        let mut c = chain(ChainState::Active, Some((5, Some("succeeded"))), None);
        if let Some(t) = c.tail.as_mut() {
            t.output_sha256 = None;
        }
        let d = decide(&view(MathKind::Pca, Some(5), Some(c.clone())));
        assert!(
            matches!(ends(&d), [End::Stop { reason, .. }] if reason.contains("result is gone")),
            "{d:?}"
        );
        assert_eq!(start(&d), None);
        let d = decide(&view(MathKind::Pca, Some(6), Some(c)));
        assert!(matches!(ends(&d), [End::Stop { .. }]), "{d:?}");
        assert_eq!(start(&d), Some(&Start::Root));
    }

    #[test]
    fn a_captures_label_is_read_from_its_first_bytes() {
        let capture = crate::math::capture::Capture::from_row(
            12,
            "prod",
            41,
            1_700_000_000_123,
            -9,
            None,
            r#"{"mod-out":null,"meta-tids":null,"in-conv":[1],"tids":[3],"pca":{"center":[0.5],"comps":[[1.0]]},"base-clusters":null,"group-clusters":null,"repness":null,"consensus":null}"#,
        )
        .unwrap();
        let bytes = capture.canonical_bytes();
        let head = &bytes[..bytes.len().min(HEAD_BYTES)];
        assert_eq!(label_of_capture_head(head).as_deref(), Some("prod"));
        assert_eq!(label_of_capture_head(&bytes[..40]), None);
        assert_eq!(label_of_capture_head(b"{\"math_env\":\"prod\"}"), None);
        assert_eq!(label_of_capture_head(b""), None);
    }

    /// A succeeded tail whose result carries this under `chain_past`.
    fn carrying(kind: MathKind, history: Option<&Value>, tick: i64, source: i64) -> Decision {
        let mut c = chain(ChainState::Active, Some((tick, Some("succeeded"))), None);
        if let Some(t) = c.tail.as_mut() {
            t.whole_history = carried::Stored::of_value(history).is_whole();
        }
        let mut v = view(kind, Some(source), Some(c));
        if kind != MathKind::Pca {
            v.upstream_root = Some(Uuid::from_u128(9));
            v.upstream = Some(Upstream {
                root_job_id: Uuid::from_u128(9),
                job_id: Uuid::from_u128(10),
                order_key: source,
                output_sha256: "cd".repeat(32),
                source_id: format!("tick:{source};capture:{}", "e".repeat(64)),
                between: 0,
            });
        }
        decide(&v)
    }

    #[test]
    fn a_chain_whose_newest_result_carries_no_whole_history_is_seeded_again() {
        use carried::{Carried, Incomplete};
        let entry = || crate::jobs::math::observe::PastUpdate::default();
        let whole = Carried {
            incomplete: None,
            updates_since_seed: 3,
            root_tick: Some(1),
            recent: vec![entry()],
            comments_at_root: None,
            in_conv_at_root: None,
            root_started_from_an_older_update: false,
        };
        let marked = |why| serde_json::to_value(Carried::incomplete(why, None, entry())).unwrap();
        let mut null_root = serde_json::to_value(&whole).unwrap();
        null_root["root_tick"] = Value::Null;
        let not_whole: Vec<(&str, Option<Value>)> = vec![
            ("absent", None),
            ("null", Some(Value::Null)),
            ("not an object", Some(json!("x"))),
            ("an unknown field", Some(json!({"updates_since_seed": 1}))),
            ("a null root tick", Some(null_root)),
            ("read_failed", Some(marked(Incomplete::ReadFailed))),
            ("history_cut", Some(marked(Incomplete::HistoryCut))),
            ("unreadable", Some(marked(Incomplete::Unreadable))),
            ("over_budget", Some(marked(Incomplete::OverBudget))),
            ("not_carried", Some(marked(Incomplete::NotCarried))),
        ];
        let whole = serde_json::to_value(&whole).unwrap();
        for kind in [MathKind::Pca, MathKind::Kmeans] {
            for (what, history) in &not_whole {
                // A newer update is due: superseded, and a root from it.
                let d = carrying(kind, history.as_ref(), 4, 5);
                assert_eq!(start(&d), Some(&Start::Root), "{kind:?} {what}");
                assert!(
                    matches!(ends(&d), [End::Supersede { root_job_id, tail_job_id, .. }]
                        if *root_job_id == Uuid::from_u128(1) && *tail_job_id == Uuid::from_u128(2)),
                    "{kind:?} {what}: {d:?}"
                );
                // None is due: nothing happens.
                assert_eq!(
                    carrying(kind, history.as_ref(), 4, 4),
                    Decision::NotDue(NotDue::Waiting),
                    "{kind:?} {what}"
                );
            }
            // A whole history continues as before.
            let d = carrying(kind, Some(&whole), 4, 5);
            assert!(ends(&d).is_empty(), "{kind:?}");
            assert!(
                matches!(start(&d), Some(Start::After(p)) if p.tick == 4),
                "{kind:?}"
            );
        }
        // Representativeness carries no history and is never seeded again
        // for it.
        let d = carrying(MathKind::Repness, None, 4, 5);
        assert!(ends(&d).is_empty());
        assert!(matches!(start(&d), Some(Start::After(_))));
        // The other decisions are the rule's as before: in flight, the tick
        // gone down, a dead job, an ended chain.
        let mut c = chain(ChainState::Active, Some((4, Some("running"))), None);
        c.tail.as_mut().unwrap().whole_history = false;
        assert_eq!(
            decide(&view(MathKind::Pca, Some(5), Some(c))),
            Decision::NotDue(NotDue::InFlight {
                job_id: Uuid::from_u128(2)
            })
        );
        let d = carrying(MathKind::Pca, None, 4, 3);
        assert!(
            matches!(ends(&d), [End::Supersede { reason, .. }] if reason.contains("went down")),
            "{d:?}"
        );
        let mut c = chain(ChainState::Active, Some((4, Some("dead"))), None);
        c.tail.as_mut().unwrap().whole_history = false;
        let d = decide(&view(MathKind::Pca, Some(5), Some(c)));
        assert!(matches!(ends(&d), [End::Stop { .. }]), "{d:?}");
        let mut c = chain(ChainState::Superseded, Some((4, Some("succeeded"))), None);
        c.tail.as_mut().unwrap().whole_history = false;
        assert_eq!(
            start(&decide(&view(MathKind::Pca, Some(5), Some(c)))),
            Some(&Start::Root)
        );
        assert_eq!(
            carrying(MathKind::Pca, None, 4, -1),
            Decision::NotDue(NotDue::Uncommitted)
        );
    }
}
