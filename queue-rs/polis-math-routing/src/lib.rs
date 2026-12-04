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
