//! The two modules the reader shares with the probe's runner
//! (`polis-topic-probe-runner`), compiled into the reader from the runner's
//! own source files: the JSON reader that refuses a key named twice, and the
//! request's name, schema and identity (`env`, `job_id`, `run_id`,
//! `attempt_id`). One definition, so the request the reader writes is the
//! request the runner reads.
//!
//! The reader does not depend on the runner's package: only these two files
//! are compiled in, and they use nothing but `serde`, `serde_json` and `std`.
//! No code of the runner that drives a container runtime is part of the
//! reader. They stay in the runner's `src/` so that its test of no database
//! access (`tests/no_database.rs`) keeps reading them.

#[path = "../../polis-topic-probe-runner/src/strict.rs"]
pub mod strict;

#[path = "../../polis-topic-probe-runner/src/request.rs"]
pub mod request;
