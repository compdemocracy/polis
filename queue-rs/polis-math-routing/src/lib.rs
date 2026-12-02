//! The routing weights job on the math worker, up to the point where a job is
//! admitted: when a conversation's routing weights are due, the capture each
//! job reads, the admission that stores it, and the chain records. Running a
//! job (building the plan, writing its stored form) is not here.
//!
//! - `settings`: the listed conversations, the rules, how many math updates
//!   make a chain due (counted in updates, never in time), the served math
//!   label, the size limit of a capture and the code identity.
//! - `read_pool`: two read-only sessions of the worker's own, reading as
//!   `polis_math_worker` with a 2 s statement timeout and a 1 s lock timeout
//!   (on the replica when one is configured).
//! - `due`: the due query, one statement over stored rows (the Python
//!   engine's `math_main` row under the served label, the chain records,
//!   their admissions and results, five columns of the queue's jobs), and the
//!   rule that reads it. The same rows give the same answer to any worker
//!   after any restart; nothing is remembered by a process.
//! - `admission`: for each due chain, the capture, its decode, then one
//!   admitting transaction that stores the capture once by its SHA-256 and
//!   the admission manifest, enqueues the job and records the chain link; a
//!   refused capture is stored on the chain's record instead.
//! - `decode`: a capture to the routing plan's frames through
//!   `polis-routing-plan` (`Projection::parse`, `frames`), a pure function.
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
pub mod decode;
pub mod due;
pub mod read_pool;
pub mod settings;

pub use polis_queue_adapter::jobs::math::MathKind;

/// The kind of every job here.
pub const KIND: MathKind = MathKind::RoutingWeights;
