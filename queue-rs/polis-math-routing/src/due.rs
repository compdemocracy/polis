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
//! - a chain that ended (stopped or superseded): a new root is due when the
//!   stored tick has moved at least k updates past the newest tick it
//!   admitted or refused, or went below it, or when its newest result names
//!   another code identity.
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
       c.root_job_id, c.state, c.refused_order_key, \
       t.job_id AS tail_job_id, t.source_id AS tail_source_id, q.state AS tail_state, \
       tr.output_sha256 AS tail_output_sha256, tr.code_digest AS tail_code_digest, \
       nr.code_digest AS newest_code_digest \
FROM want w \
LEFT JOIN public.math_main m ON m.zid = w.zid AND m.math_env = $4::text \
LEFT JOIN LATERAL ( \
  SELECT c.root_job_id, c.state, c.refused_order_key, c.chain_key \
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

/// A chain's newest job, as the due query read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tail {
    pub job_id: Uuid,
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
    pub tail: Option<Tail>,
    pub newest_code_digest: Option<String>,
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
    let chains = settings.chains();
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
    let base = newest(chain.tail.as_ref().map(|t| t.tick), chain.refused_order_key);
    let newest_code = chain.newest_code_digest.as_deref();
    if chain.state != ChainState::Active {
        return if restart(tick, base, k, newest_code, code) {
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
        let start = restart(tick, Some(base), k, newest_code, code).then_some(Start::Root);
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
            tail: tail.map(|(tick, s)| Tail {
                job_id: Uuid::from_u128(2),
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
        let stopped = || Some(chain(ChainState::Stopped, Some((5, "dead")), Some(6)));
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
        // A chain this action stops (its job dead) and that moved on: on it.
        let d = due_of(
            view(
                Some(6),
                Some(chain(ChainState::Active, Some((5, "dead")), None)),
            ),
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
        // A dead or cancelled newest job stops the chain; a new root waits for the next update.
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
            assert_eq!(starts(&d), Some(&Start::Root));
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
        // An ended chain: a new root at the next update, below its tick, or on a new code identity.
        let stopped = || Some(chain(ChainState::Stopped, Some((5, "dead")), None));
        assert!(matches!(
            decide(&view(Some(5), stopped()), 1, CODE),
            Decision::NotDue(_)
        ));
        assert_eq!(
            starts(&decide(&view(Some(6), stopped()), 1, CODE)),
            Some(&Start::Root)
        );
        assert_eq!(
            starts(&decide(&view(Some(1), stopped()), 1, CODE)),
            Some(&Start::Root)
        );
        assert_eq!(
            starts(&decide(&view(Some(5), stopped()), 1, OTHER)),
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
