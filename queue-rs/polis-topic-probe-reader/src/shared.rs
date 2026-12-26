//! The modules the reader shares with the probe's runner
//! (`polis-topic-probe-runner`), compiled into the reader from the runner's
//! own source files: the JSON reader that refuses a key named twice; the
//! request's name, schema and identity (`env`, `job_id`, `run_id`,
//! `attempt_id`); the probe's one scratch directory (how it is made, how a
//! request directory in it is recognised, and how it is cleared); and the
//! catching of the signals that end a run early. One definition each, so the
//! request the reader writes is the request the runner reads, and the
//! scratch the reader makes is the one the runner clears.
//!
//! The reader does not depend on the runner's package: only these four files
//! are compiled in, and they use nothing but `serde`, `serde_json` and `std`
//! (and the C library's `signal`, which `std` links). No code of the runner
//! that drives a container runtime is part of the reader. They stay in the
//! runner's `src/` so that its test of no database access
//! (`tests/no_database.rs`) keeps reading them.

#[path = "../../polis-topic-probe-runner/src/strict.rs"]
pub mod strict;

#[path = "../../polis-topic-probe-runner/src/request.rs"]
pub mod request;

#[path = "../../polis-topic-probe-runner/src/scratch.rs"]
pub mod scratch;

#[path = "../../polis-topic-probe-runner/src/interrupt.rs"]
pub mod interrupt;
