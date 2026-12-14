//! The routing weights job (the comment scores) on the math worker: when a
//! conversation's routing weights are due, the capture each job reads, the
//! admission that stores it, the chain records, the run of a job (the plan
//! built from the stored capture, written in its stored form) and the program
//! that runs it all.
//!
//! - `settings`: the listed conversations, the rules, how many math updates
//!   make a chain due (counted in updates, never in time), the served math
//!   label and the size limit of a capture.
//! - `read_pool`: two read-only sessions of the worker's own, reading as
//!   `polis_math_worker` with a 2 s statement timeout and a 1 s lock timeout
//!   (the due query's on the primary, the captures' on the replica when one
//!   is configured).
//! - `capture`: routing's own capture, one statement over one `math_main`
//!   row reading only the seven keys the routing plan reads, each
//!   `base-clusters` members list counted and never named: no participant id
//!   leaves the database or is stored.
//! - `due`: the due query, one statement over stored rows (the Python
//!   engine's `math_main` row under the served label, the chain records,
//!   their admissions and results, five columns of the queue's jobs), and the
//!   rule that reads it. The same rows give the same answer to any worker
//!   after any restart; nothing is remembered by a process.
//! - `admission`: for each due chain, the capture, its decode, then one
//!   admitting transaction that stores the capture once by its SHA-256 and
//!   the admission manifest, enqueues the job and records the chain link; a
//!   refused capture is stored on the chain's record instead.
//! - `CODE_DIGEST`: the code identity, built in. The admission records it,
//!   the due rule compares the newest result's with it, and the run reports
//!   it as its output's code identity; it is no setting.
//! - `decode`: a capture to the routing plan's frames through
//!   `polis-routing-plan` (`Projection::parse`, `frames`), a pure function.
//! - `step`: one job's run: the stored capture and the chain's previous
//!   result by their digests, then the plan and its stored form, computed
//!   with no connection; what it read is its run record.
//! - `program`: the math worker's loop with this step and this admission, the
//!   binary `polis-routing-jobs`, off unless `POLIS_JOBS_ROUTING_WORKER=1`.
//!
//! The participation path stays clear: every read here is a plain `SELECT`
//! on the worker's own read-only sessions (`ACCESS SHARE` only, on
//! `math_main` and the math and queue tables), released before anything is
//! decoded; every write is on the queue's tables (through the queue's own
//! functions) and migration 000051's tables, which no vote, comment or
//! next-comment request reads. No vote is read here.
//!
//! The boxes keep nothing: what is due, what was refused and which chain is
//! active are rows in Postgres.
pub mod admission;
pub mod capture;
pub mod decode;
pub mod due;
pub mod program;
pub mod read_pool;
pub mod settings;
pub mod step;

pub use polis_queue_adapter::jobs::math::MathKind;

/// The kind of every job here.
pub const KIND: MathKind = MathKind::RoutingWeights;

/// The code identity of this build of the routing weights job: SHA-256, as
/// 64 lowercase hex, over the sources of the crates that decide what a
/// routing job computes (this crate, `polis-routing-plan` and
/// `polis-routing-equation`: each one's `Cargo.toml`, build script and
/// `src/`), taken by this crate's build script. One constant for the
/// admission's record, the due rule's comparison and the run's reported
/// `Output.code_digest`: the run must report exactly this value, or every
/// pass would supersede the chain it just completed.
pub const CODE_DIGEST: &str = env!("POLIS_MATH_ROUTING_CODE_DIGEST");

const _: () = assert!(CODE_DIGEST.len() == 64);

pub use polis_queue_adapter::jobs::math::routing_policy as policy;

/// Environment override for the monotonic worker build rank (defaults to
/// [`RELEASE_RANK`] derived from `VERSION`). Setting a strictly higher rank on
/// a rolled-back image enables intentional rollback without manual SQL.
pub const ENV_BUILD_RANK: &str = "POLIS_JOBS_ROUTING_BUILD_RANK";
/// Optional comma-separated transient retry backoff delays in seconds (for
/// example `60,120`; default `0` for immediate repeat).
pub const ENV_RETRY_BACKOFF_SECONDS: &str = "POLIS_JOBS_ROUTING_RETRY_BACKOFF_SECONDS";
/// Optional minimum age in seconds before rechecking an `over_limit` capture
/// refusal on a changed source generation (default 300).
pub const ENV_OVER_LIMIT_RECHECK_SECONDS: &str = "POLIS_JOBS_ROUTING_OVER_LIMIT_RECHECK_SECONDS";
/// When set to `1`, refuse startup if `QUEUE_ENV` already holds non-routing
/// math chains.
pub const ENV_REQUIRE_DEDICATED_ENV: &str = "POLIS_JOBS_ROUTING_REQUIRE_DEDICATED_ENV";

/// Monotonic release rank derived from `VERSION` at build time
/// (`major * 1_000_000 + minor * 1_000 + patch`).
pub const RELEASE_RANK: i64 = parse_const_rank(env!("POLIS_MATH_ROUTING_RELEASE_RANK"));

const fn parse_const_rank(s: &str) -> i64 {
    let bytes = s.as_bytes();
    let mut acc: i64 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < b'0' || b > b'9' {
            panic!("invalid POLIS_MATH_ROUTING_RELEASE_RANK");
        }
        acc = acc * 10 + (b - b'0') as i64;
        i += 1;
    }
    if acc < 1 {
        panic!("POLIS_MATH_ROUTING_RELEASE_RANK must be positive");
    }
    acc
}

/// Typed runtime settings for `math_routing_heads` mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadRuntime {
    pub build_rank: i64,
    pub policy: policy::RoutingHeadPolicy,
    pub require_dedicated_env: bool,
}

impl Default for HeadRuntime {
    fn default() -> Self {
        Self {
            build_rank: RELEASE_RANK,
            policy: policy::RoutingHeadPolicy::default(),
            require_dedicated_env: true,
        }
    }
}

impl HeadRuntime {
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let build_rank = match get(ENV_BUILD_RANK).filter(|v| !v.trim().is_empty()) {
            None => RELEASE_RANK,
            Some(v) => {
                let parsed: i64 = v
                    .trim()
                    .parse()
                    .map_err(|_| anyhow::anyhow!("{ENV_BUILD_RANK}: must be a positive integer"))?;
                anyhow::ensure!(parsed >= 1, "{ENV_BUILD_RANK}: must be at least 1");
                parsed
            }
        };
        let transient_backoff_secs = match get(ENV_RETRY_BACKOFF_SECONDS) {
            None => policy::RoutingHeadPolicy::default().transient_backoff_secs,
            Some(raw) if raw.trim().is_empty() => Vec::new(),
            Some(raw) => {
                let mut out = Vec::new();
                for part in raw.split(',') {
                    let s = part.trim();
                    if s.is_empty() {
                        continue;
                    }
                    let secs: u64 = s.parse().map_err(|_| {
                        anyhow::anyhow!("{ENV_RETRY_BACKOFF_SECONDS}: invalid seconds value")
                    })?;
                    anyhow::ensure!(
                        secs <= 86_400,
                        "{ENV_RETRY_BACKOFF_SECONDS}: delay exceeds 86400s"
                    );
                    out.push(secs);
                }
                anyhow::ensure!(
                    out.len() <= 8,
                    "{ENV_RETRY_BACKOFF_SECONDS}: at most 8 retry delays supported"
                );
                out
            }
        };
        let over_limit_recheck_secs =
            match get(ENV_OVER_LIMIT_RECHECK_SECONDS).filter(|v| !v.trim().is_empty()) {
                None => policy::DEFAULT_OVER_LIMIT_RECHECK_SECS,
                Some(v) => v.trim().parse().map_err(|_| {
                    anyhow::anyhow!("{ENV_OVER_LIMIT_RECHECK_SECONDS}: invalid seconds value")
                })?,
            };
        // Dedicated routing queue environment is unconditionally required on 000061.
        if let Some(v) = get(ENV_REQUIRE_DEDICATED_ENV).filter(|s| !s.trim().is_empty()) {
            anyhow::ensure!(
                v.trim() == "1",
                "{ENV_REQUIRE_DEDICATED_ENV}: shared routing environments are refused"
            );
        }
        let require_dedicated_env = true;
        Ok(Self {
            build_rank,
            policy: policy::RoutingHeadPolicy {
                transient_backoff_secs,
                over_limit_recheck_secs,
            },
            require_dedicated_env,
        })
    }
}
