# polis-math-routing

The routing weights job (the comment scores) on the math worker. It decides when a conversation's routing weights are due, takes the capture of the Python engine's math update that the job will read, admits the job, and runs it: it builds the plan from the stored capture and writes the plan's stored form. It keeps the chain records that say which chain of jobs is current. Nothing here serves a participant: a program that only draws reads the stored form through `polis-routing-draw`.

## What is due

A query over stored rows, never a timer. For each listed conversation and rule, the due query reads the Python engine's `math_main` row under the served label (its `math_tick` and `modified`, never the document), the chain of that conversation and rule, the chain's newest job and its state in the queue, and the newest result's code identity. Then:

- a row with `math_tick` below 0, or no row: not due;
- an active chain whose newest job has not finished: not due (one job in flight per chain);
- an active chain: due once the stored `math_tick` has moved at least k updates past the newest tick the chain admitted or refused (k is a setting, counted in updates, 1 by default); in a surge the newest tick is taken, and the job records how many updates it skipped;
- an active chain whose newest job is dead or cancelled: stopped with that reason; a new chain starts at the next update;
- a tick lower than the chain's: the chain is superseded and a new one starts from that update;
- a new code identity: the chain is superseded and a new one starts, once. The code identity is built in, not a setting: a digest of the sources of this crate, `polis-routing-plan` and `polis-routing-equation`, taken by `build.rs` (`CODE_DIGEST`). The admission records it, the due rule compares with it, and the run reports it, so a chain this build completed is never due again on the same update;
- oldest waiting update first.

Any worker, after any restart, gets the same answer from the same rows.

## Admission

For each due chain: the capture, its decode into the routing plan's frames (`polis-routing-plan`), then one transaction that stores the capture once by its SHA-256, stores the admission manifest (the capture's digest, `math_tick`, T, the previous job and its output digest or none, the rule and its digest, k, the skipped updates, the code identity) and enqueues the job; its source id is `tick:<math_tick>;capture:<sha256>`.

The capture is routing's own (`src/capture.rs`): one statement over the `math_main` row, on the worker's own read-only session, reading only the seven keys the routing plan reads (`group-votes`, `pca.comment-extremity`, `tids`, `meta-tids`, `comment-priorities`, `group-clusters`, and `base-clusters` as its ids and members). Each members list is replaced in the statement by a list of zeros of the same length, since the plan only counts them: no participant id leaves the database or is stored. The size limit measures exactly these keys. The decode reads the capture back from the bytes that are stored, as the run will.

A capture the plan crate refuses, or one over the size limit, is stored as a refused capture and is never read again: on the active chain's record; on the ended chain's record when the chain is due again only because the tick moved on (so repeated refusals add no chain and no queue job); and otherwise (no chain yet, a tick that went down, a new code identity) as a new chain stopped from the start.

## The run

`src/step.rs`, in the math worker's shape: read, release, compute, finish. The step reads its admission manifest and, from it alone, the stored capture by its digest and the chain's previous result by its job id and output digest (none for a chain's first job), each checked against the digest named. It never reads `math_main`, so Python's later updates change nothing. It then builds the plan (`polis-routing-plan`, the rules that crate builds) and writes its stored form (`routing-plan-stored/1`) with no connection, and reads that form back with the reader the web side uses before it is stored. The worker's finishing transaction writes it with the job's success, or not at all when the attempt lost its lease.

The stored form names the rule, its digest and the source id its draws name. The run record, the result's stored input (`polis-math.routing-run/1`, canonical JSON), names the rest: the capture's digest, source id, `math_tick` and T, the previous job and its output digest, the updates skipped, k, the storage convention and the code identity. Nothing stored names the time, the machine or the job itself, so the same inputs give the same bytes.

A job has one attempt. Any failure ends it and stops its chain with the reason, and the next update starts a new chain; the queue's backoff never repeats it. For `stored-weights/1` the stored scores are Python's own `comment-priorities` of the same update, equal bit for bit (a test holds that on the Python writer's own row and on the two public conversations).

## The program

`polis-routing-jobs` is the math worker's loop (`polis_queue_adapter::jobs::math::run_program`) with this step and this admission, in a process of its own: a routing weights job never waits behind a PCA job, and a math step that hangs cannot stop it. It claims and admits only kind `routing_weights`; `polis-jobs` has no step for that kind and refuses to start with it. The reaper and the sweeps of ended chains are the class's, so either program does them for both. After a job the loop admits again at once, so in a surge a chain takes the newest update as soon as it is free.

It is off by default: without `POLIS_JOBS_ROUTING_WORKER=1` it exits 0 before reading any other setting or opening any connection. That is its only switch. Its other settings:

- `QUEUE_DATABASE_URL`, `QUEUE_ENV`, `POLIS_JOBS_TRANSPORT` with its CA file and host allowlist, `POLIS_JOBS_PASSWORD_FILE`, the lease, heartbeat, reap and poll intervals, and `POLIS_JOBS_MATH_STEP_MAX_SECONDS`, as for `polis-jobs`. The login is the math worker's: one role granted both `polis_queue_executor` and `polis_math_worker`, any other refused. The class, kinds and stages are not settings here.
- `POLIS_JOBS_ROUTING_CONVERSATIONS`, the internal ids listed (required; never every conversation), `POLIS_JOBS_ROUTING_MATH_ENV`, the served math label, and `POLIS_JOBS_ROUTING_RULES`, one rule per line in its canonical text, with a tab and its count policy when it reads base counts. Today's scores are `{"rule":"stored-weights/1","params":{},"terms":[]}`.
- `POLIS_JOBS_ROUTING_EVERY_UPDATES` and `POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES`, both optional.

What it does once a job has committed is a seam, empty today: a `Program` gives the loop an `AfterCommit`, which is called with the worker's own connection, outside any transaction, only after a committed success.

A new build and an old one must not run side by side: each would supersede the other's chains. Replace the process (stop, then start).

## How the participation path stays clear

Every read is a plain `SELECT` on the worker's own two read-only sessions (2 s statement timeout, 1 s lock timeout, reading as `polis_math_worker`; the due query's on the primary, since it reads small rows the worker has just written there, and the captures' on the replica when one is configured): `ACCESS SHARE` only, released before anything is decoded. Every write is on the queue's tables (through the queue's functions) and migration 000051's tables, which no vote, comment or next-comment request reads. No vote is read.

## Why a crate of its own

`polis-api` depends on the `polis-jobs` package and must never reach a crate that computes routing weights (`ci/local/polis-api.sh`). This crate depends on both; `polis-api` depends on neither this crate nor the routing crates.

## Tests

`cargo test -p polis-math-routing` runs the unit tests. The database tests need a throwaway PostgreSQL 17 (`queue-rs/compose.yml`) and `POLIS_JOBS_TEST_DATABASE_URL`:

    cargo test -p polis-math-routing --features jobs-integration --test routing --test run
