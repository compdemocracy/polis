# polis-math-routing

The routing weights job on the math worker, up to the point where a job is admitted. It decides when a conversation's routing weights are due, takes the capture of the Python engine's math update that the job will read, and admits the job; it keeps the chain records that say which chain of jobs is current. Running a job (building the plan from the capture, writing its stored form) is a later piece.

## What is due

A query over stored rows, never a timer. For each listed conversation and rule, the due query reads the Python engine's `math_main` row under the served label (its `math_tick` and `modified`, never the document), the chain of that conversation and rule, the chain's newest job and its state in the queue, and the newest result's code identity. Then:

- a row with `math_tick` below 0, or no row: not due;
- an active chain whose newest job has not finished: not due (one job in flight per chain);
- an active chain: due once the stored `math_tick` has moved at least k updates past the newest tick the chain admitted or refused (k is a setting, counted in updates, 1 by default); in a surge the newest tick is taken, and the job records how many updates it skipped;
- an active chain whose newest job is dead or cancelled: stopped with that reason; a new chain starts at the next update;
- a tick lower than the chain's: the chain is superseded and a new one starts from that update;
- a new code identity: the chain is superseded and a new one starts, once;
- oldest waiting update first.

Any worker, after any restart, gets the same answer from the same rows.

## Admission

For each due chain: the capture (one statement over the `math_main` row, on the worker's own read-only session), its decode into the routing plan's frames (`polis-routing-plan`), then one transaction that stores the capture once by its SHA-256, stores the admission manifest (the capture's digest, `math_tick`, T, the previous job and its output digest or none, the rule and its digest, k, the skipped updates, the code identity) and enqueues the job; its source id is `tick:<math_tick>;capture:<sha256>`. A capture the plan crate refuses, or one over the size limit, is stored as the chain's refused capture and is never read again.

## How the participation path stays clear

Every read is a plain `SELECT` on the worker's own two read-only sessions (2 s statement timeout, 1 s lock timeout, reading as `polis_math_worker`, the replica when configured): `ACCESS SHARE` only, released before anything is decoded. Every write is on the queue's tables (through the queue's functions) and migration 000051's tables, which no vote, comment or next-comment request reads. No vote is read.

## Why a crate of its own

`polis-api` depends on the `polis-jobs` package and must never reach a crate that computes routing weights (`ci/local/polis-api.sh`). This crate depends on both; `polis-api` depends on neither this crate nor the routing crates.

## Tests

`cargo test -p polis-math-routing` runs the unit tests. The database tests need a throwaway PostgreSQL 17 (`queue-rs/compose.yml`) and `POLIS_JOBS_TEST_DATABASE_URL`:

    cargo test -p polis-math-routing --features jobs-integration --test routing
