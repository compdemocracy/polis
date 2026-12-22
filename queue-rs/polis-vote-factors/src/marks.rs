//! Local opt-in follow-up to a completed vote-only job. The factor job did
//! not capture high_priority. Bind these flags separately to the exact vote
//! prefix read here. The flags describe recorded responses, never whether a
//! button was shown, and cannot establish who authored a comment.
//!
//! No request handler calls this code. Use a dedicated loopback session on a
//! disposable database. No writes. Individual responses stay inside the
//! reader and its training step, which runs after the transaction ends.

use crate::{
    expected, fit,
    importance::{Mark, Model, Observation, Target, train},
    job::Manifest,
};
use anyhow::{Context, Result, ensure};
use polis_learning_draw::{
    Expected, MAX_BYTES, Snapshot,
    importance::{Counts, Profile},
};
use polis_pca_kmeans::{Pid, Tid, Vote, votes::StorageConvention};
use polis_queue_adapter::{
    jobs::math::store::{self, JobContext, ResultRow},
    math::{
        capture,
        votes::{PAGE_ROWS, VOTES_SCHEMA},
    },
};
use postgres::{Client, IsolationLevel};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    #[default]
    Disabled,
    /// The source is not known to record flags. Do not create zero counts.
    Unknown,
    /// Read stored flags only. False includes the database default.
    Observed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Readout {
    Disabled,
    Unknown,
    Observed(Observed),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Observed {
    rows: Vec<Counts>,
    /// Latest responses removed from both totals because of conflicting ties.
    pub ambiguous: u32,
    /// Distinct from the worker's vote identity. Pin this as well as the
    /// active generation if the caller reuses any product of these flags.
    pub marks_sha256: [u8; 32],
}

impl Observed {
    /// One row per fitted comment, ordered by tid. A 0/0 row means no
    /// unambiguous flags. Counts include passes and may include author votes.
    pub fn counts(&self) -> Vec<Counts> {
        self.rows.clone()
    }
}

/// Return only counts and their source digest. Callers cannot supply a
/// callback that copies out participant IDs or individual responses.
///
/// ```compile_fail,E0603
/// use polis_vote_factors::marks::read_with;
/// ```
pub fn read(
    db: &mut Client,
    result: &ResultRow,
    job: &JobContext,
    active: &Expected,
    now_ms: i64,
    mode: Mode,
) -> Result<Readout> {
    read_with(db, result, job, active, now_ms, mode, |_| Ok(())).map(|x| x.0)
}

/// Train on recorded flags through `active.last_vote_ms`. Disabled and unknown
/// sources return no model. Use only with inputs independently verified to
/// exclude author votes. The read cannot identify authors from these grants.
pub fn read_and_train(
    db: &mut Client,
    result: &ResultRow,
    job: &JobContext,
    active: &Expected,
    now_ms: i64,
    mode: Mode,
) -> Result<(Readout, Option<Model>)> {
    read_with(db, result, job, active, now_ms, mode, |rows| {
        let cutoff = active.last_vote_ms.checked_add(1).context("marks_cutoff")?;
        train(rows, Target::RecordedFlag, cutoff).map_err(anyhow::Error::msg)
    })
}

fn read_with<T>(
    db: &mut Client,
    result: &ResultRow,
    job: &JobContext,
    active: &Expected,
    now_ms: i64,
    mode: Mode,
    consume: impl FnOnce(&[Observation]) -> Result<T>,
) -> Result<(Readout, Option<T>)> {
    match mode {
        Mode::Disabled => return Ok((Readout::Disabled, None)),
        Mode::Unknown => return Ok((Readout::Unknown, None)),
        Mode::Observed => {}
    }
    ensure!(
        job.env().starts_with("factors_") && job.env().len() > 8,
        "marks_scope"
    );
    ensure!(
        result.output.len() <= MAX_BYTES && expected(result, job)? == *active,
        "marks_active"
    );
    let snapshot = Snapshot::load(&result.output, *active, now_ms).context("marks_snapshot")?;
    let m = Manifest::check(job)?;
    // No fitted vectors or training matrices cross the transaction boundary.
    let rows = fetch(db, result, job, active, &m)?;
    let digest = verify(&rows, active, &m)?;
    let (counts, ambiguous, observations) = summarize(&rows, &m.excluded)?;
    drop(rows);
    // Check the complete set of comments in order. Missing rows differ
    // from known zero counts.
    Profile::new(&snapshot, active, &counts).map_err(|_| anyhow::anyhow!("marks_scope"))?;
    let product = consume(&observations)?;
    Ok((
        Readout::Observed(Observed {
            rows: counts,
            ambiguous,
            marks_sha256: digest,
        }),
        Some(product),
    ))
}

// The last sort key is new. It orders flags on otherwise identical rows
// without disturbing the order covered by the existing vote hash.
const SQL: &str = "SELECT zid,tid,pid,created,vote,high_priority FROM public.votes
    WHERE zid=$1 AND created IS NOT NULL AND created <= $2
    ORDER BY zid,tid,pid,created,vote,high_priority LIMIT $3";

#[derive(Clone, Copy)]
struct Row {
    vote: Vote,
    flag: bool,
}

fn fetch(
    db: &mut Client,
    result: &ResultRow,
    job: &JobContext,
    active: &Expected,
    m: &Manifest,
) -> Result<Vec<Row>> {
    let start = Instant::now();
    let mut tx = db
        .build_transaction()
        .read_only(true)
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()?;
    tx.batch_execute("SET LOCAL ROLE polis_math_worker;
        SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='200ms';
        SET LOCAL idle_in_transaction_session_timeout='2s'; SET LOCAL max_parallel_workers_per_gather=0")?;
    let env = job.env();
    let chain = store::active_chain(&mut tx, env, job.zid(), job.kind(), job.chain_key())?
        .context("marks_inactive")?;
    ensure!(
        chain.root_job_id == job.root_job_id()
            && store::is_sole_tail(&mut tx, env, job.root_job_id(), job.job_id())?,
        "marks_tail"
    );
    let completed: bool = tx
        .query_one(
            "SELECT EXISTS(
          SELECT 1 FROM public.math_job_results r
          JOIN public.polis_queue_jobs q ON q.env=r.env AND q.job_id=r.job_id
          WHERE r.env=$1 AND r.job_id=$2 AND r.root_job_id=$3 AND r.order_key=$4
            AND r.code_digest=$5 AND r.input_digest=$6 AND r.output_sha256=$7
            AND q.stage='math_compute' AND q.state='succeeded')",
            &[
                &env,
                &job.job_id(),
                &chain.root_job_id,
                &active.tick,
                &result.code_digest,
                &result.input_digest,
                &result.output_sha256,
            ],
        )?
        .try_get(0)?;
    ensure!(completed, "marks_result");
    let c = capture::read_capture_in(
        &mut tx,
        active.zid,
        &m.label,
        capture::DEFAULT_PROJECTION_LIMIT,
    )?;
    ensure!(
        c.digest() == m.capture
            && c.math_tick() == active.tick
            && c.t() == active.last_vote_ms
            && c.moderated_out()
                .union(c.meta_tids())
                .map(|tid| tid.0)
                .eq(m.excluded.iter().copied()),
        "marks_capture"
    );

    // Refuse an overflow row rather than treating the first page as complete.
    let max = usize::try_from(m.rows)?;
    ensure!((1..=fit::MAX_VOTES).contains(&max), "marks_bound");
    let cap = i64::try_from(max)? + 1;
    let stmt = tx.prepare(SQL)?;
    let portal = tx.bind(&stmt, &[&active.zid, &active.last_vote_ms, &cap])?;
    let mut rows = Vec::with_capacity(max);
    loop {
        let page = tx.query_portal(&portal, PAGE_ROWS)?;
        let n = page.len();
        ensure!(n <= max - rows.len(), "marks_overflow");
        for r in page {
            let zid: i32 = r.try_get(0)?;
            let raw: Option<i16> = r.try_get(4)?;
            let vote = Vote {
                tid: Tid(r.try_get(1)?),
                pid: Pid(r.try_get(2)?),
                created: r.try_get(3)?,
                choice: StorageConvention::CURRENT
                    .decode(raw.map(i32::from))
                    .context("marks_choice")?,
            };
            ensure!(
                zid == active.zid && vote.created <= active.last_vote_ms,
                "marks_scope"
            );
            rows.push(Row {
                vote,
                flag: r.try_get(5)?,
            });
        }
        ensure!(start.elapsed() <= Duration::from_secs(15), "marks_deadline");
        if n < PAGE_ROWS as usize {
            break;
        }
    }
    tx.commit()?;
    ensure!(rows.len() == max, "marks_missing");
    Ok(rows)
}

/// Reproduce math::votes::Reader's exact byte ordering and distinct duplicate
/// counter. Changes to the flags alone also change a separate source digest.
fn verify(rows: &[Row], id: &Expected, m: &Manifest) -> Result<[u8; 32]> {
    let mut votes = Sha256::new();
    votes.update(format!(
        "{VOTES_SCHEMA}\nstorage-agree={}\n",
        m.storage_agree
    ));
    let mut flags = Sha256::new();
    flags.update(b"polis-math.observed-marks/1\n");
    flags.update(id.capture);
    flags.update(id.output_sha256);
    let mut previous = None;
    let mut duplicates = 0u64;
    for row in rows {
        let v = row.vote;
        let raw = StorageConvention::CURRENT.encode(v.choice) as i16;
        votes.update(id.zid.to_be_bytes());
        votes.update(v.tid.0.to_be_bytes());
        votes.update(v.pid.0.to_be_bytes());
        votes.update(v.created.to_be_bytes());
        votes.update(raw.to_be_bytes());
        duplicates += u64::from(previous == Some(v));
        previous = Some(v);
        flags.update([u8::from(row.flag)]);
    }
    ensure!(
        duplicates == m.duplicates && format!("{:x}", votes.finalize()) == m.votes,
        "marks_votes_changed"
    );
    // The factor capture already includes the vote digest and cutoff.
    Ok(flags.finalize().into())
}

/// Match the worker's exact latest choice. If multiple incompatible events
/// occupy the last millisecond we cannot identify the mark for that response.
fn summarize(rows: &[Row], excluded: &[i32]) -> Result<(Vec<Counts>, u32, Vec<Observation>)> {
    let mut output = Vec::new();
    let mut observations = Vec::new();
    let mut ambiguous = 0;
    for item in rows.chunk_by(|a, b| a.vote.tid == b.vote.tid) {
        let tid = item[0].vote.tid.0;
        if excluded.binary_search(&tid).is_ok() {
            continue;
        }
        ensure!(output.len() < fit::MAX_ROWS, "marks_tids");
        let mut counts = Counts {
            tid,
            responses: 0,
            marked: 0,
        };
        for group in item.chunk_by(|a, b| a.vote.pid == b.vote.pid) {
            let last = group.last().context("marks_empty")?;
            let disputed = group
                .iter()
                .rev()
                .take_while(|r| r.vote.created == last.vote.created)
                .any(|r| r.vote.choice != last.vote.choice || r.flag != last.flag);
            let mark = if disputed {
                ambiguous += 1;
                Mark::Unavailable
            } else {
                counts.responses += 1;
                counts.marked += u32::from(last.flag);
                Mark::ExportOnly(last.flag)
            };
            observations.push(Observation {
                vote: last.vote,
                mark,
            });
        }
        output.push(counts);
    }
    Ok((output, ambiguous, observations))
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_pca_kmeans::VoteChoice::{self, Agree, Disagree, Pass};

    fn event(pid: i32, tid: i32, created: i64, choice: VoteChoice, flag: bool) -> Row {
        Row {
            vote: Vote {
                pid: Pid(pid),
                tid: Tid(tid),
                created,
                choice,
            },
            flag,
        }
    }

    #[test]
    fn a_clean_newer_answer_resolves_an_earlier_conflict() -> Result<()> {
        let e = [
            event(1, 0, 1, Agree, false),
            event(1, 0, 1, Agree, true),
            event(1, 0, 2, Disagree, false),
            event(2, 0, 1, Pass, true),
            event(2, 0, 1, Pass, true),
            event(3, 1, 1, Agree, true),
        ];
        let (counts, ambiguous, latest) = summarize(&e, &[1])?;
        assert_eq!(
            counts,
            [Counts {
                tid: 0,
                responses: 2,
                marked: 1
            }]
        );
        assert_eq!(ambiguous, 0);
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0].vote.choice, Disagree);
        assert!(latest[0].mark == Mark::ExportOnly(false));
        assert_eq!(latest[1].vote.choice, Pass);
        assert!(latest[1].mark == Mark::ExportOnly(true));
        Ok(())
    }

    #[test]
    fn recorded_flags_never_establish_an_offered_control() -> Result<()> {
        let mut rows = vec![
            event(1, 0, 1, Agree, true),
            event(1, 0, 2, Disagree, false),
            event(2, 0, 1, Pass, false),
            event(2, 0, 2, Agree, true),
            event(3, 0, 2, Pass, true),
            event(3, 0, 2, Pass, true),
            event(4, 0, 2, Agree, false),
            event(4, 0, 2, Disagree, false),
        ];
        // Provide enough outcomes to fit a model if the labels are admissible.
        rows.extend((0..40).map(|pid| event(pid, 1, 2, Agree, pid % 2 == 0)));
        let (_, ambiguous, latest) = summarize(&rows, &[])?;
        assert_eq!(ambiguous, 1);
        assert_eq!(latest.len(), 44);
        assert!(
            latest
                .iter()
                .all(|x| matches!(x.mark, Mark::Unavailable | Mark::ExportOnly(_)))
        );
        assert_eq!(latest[0].vote.choice, Disagree);
        assert!(latest[0].mark == Mark::ExportOnly(false));
        assert_eq!(latest[1].vote.choice, Agree);
        assert!(latest[1].mark == Mark::ExportOnly(true));
        assert_eq!(latest[2].vote.choice, Pass);
        assert!(latest[2].mark == Mark::ExportOnly(true));
        assert!(latest[3].mark == Mark::Unavailable);
        assert!(train(&latest, Target::Offered, 3).is_err());
        assert!(train(&latest, Target::RecordedFlag, 3).is_ok());
        Ok(())
    }

    #[test]
    fn all_conflicting_latest_pairs_are_unknown_even_when_the_flags_agree() -> Result<()> {
        for x in [Agree, Disagree, Pass] {
            for y in [Agree, Disagree, Pass] {
                for left in [true, false] {
                    for right in [true, false] {
                        let e = [event(2, 7, 8, x, left), event(2, 7, 8, y, right)];
                        let (counts, ambiguous, latest) = summarize(&e, &[])?;
                        let accepted = x == y && left == right;
                        assert_eq!(
                            counts,
                            [Counts {
                                tid: 7,
                                responses: u32::from(accepted),
                                marked: u32::from(accepted && right)
                            }]
                        );
                        assert_eq!(ambiguous, u32::from(!accepted));
                        assert_eq!(latest.len(), 1);
                        assert!(
                            latest[0].mark
                                == if accepted {
                                    Mark::ExportOnly(right)
                                } else {
                                    Mark::Unavailable
                                }
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
