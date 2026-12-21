# polis-math-routing

The routing weights job (the comment scores) on the math worker. It decides when a conversation's routing weights are due, takes the capture of the Python engine's math update that the job will read, admits the job, and runs it: it builds the plan from the stored capture and writes the plan's stored form. It keeps the chain records that say which chain of jobs is current. Nothing here serves a participant: a program that only draws reads the stored form through `polis-routing-draw`.

## What is due

A query over stored rows, never a timer. For each listed conversation and rule, the due query reads the Python engine's `math_main` row under the served label (its `math_tick` and `modified`, never the document), the chain of that conversation and rule, the chain's newest job and its state in the queue, and the newest result's code identity. Then:

- a row with `math_tick` below 0, or no row: not due;
- an active chain whose newest job has not finished: not due (one job in flight per chain);
- an active chain: due once the stored `math_tick` has moved at least k updates past the newest tick the chain admitted or refused (k is a setting, counted in updates, 1 by default); in a surge the newest tick is taken, and the job records how many updates it skipped;
- a dead or cancelled job stops its active chain. The recorded reason determines whether a new chain can start (below).
- a chain whose newest job was lost, its first job included: a new chain starts at once for the same update, once for each build (below);
- a tick lower than the chain's: the chain is superseded and a new one starts from that update;
- a new code identity: the chain is superseded and a new one starts, once. The code identity is built in, not a setting: a digest of the sources of this crate, `polis-routing-plan` and `polis-routing-equation`, taken by `build.rs` (`CODE_DIGEST`). The admission records it, the due rule compares with it, and the run reports it, so a chain this build completed is never due again on the same update;
- oldest waiting update first.

Any worker, after any restart, gets the same answer from the same rows.

### A lost job, and a refused one

A job has one attempt. When it ends without a result, two stored facts say which of the two it was: the queue's state of the job, `dead`, and the chain's `last_failure_reason`.

- **Lost**: no reason was recorded (the process died and the reaper ended the job when its lease ran out), or the reason is one the worker records when the database did not answer or the step was never started (`math_context_unreadable`, `math_reads_failed`, `routing_reads_failed`, `math_finish_failed`, `math_step_not_started`). The input was never refused, so the same update is admitted again, as a new chain's first job.
- **Refused** jobs with a terminal step failure, including a mismatch in the stored weights, stop the chain across updates and restarts. An operator must supersede the stopped root before another job can run for that key.

When the reason is absent because the write that records it was itself lost, the job counts as lost, and a refused input is run once more for nothing. When the queue no longer holds the job, its state cannot be read and the chain waits for the next update.

The bound on retries of lost jobs is stored. The new job's source id names the same update and then the builds that did it again (`tick:<n>;capture:<sha256>;again:<12 characters of the code identity>`, more than one separated by commas, at most eight). A build named there does not do it again. A job that is lost every time stops after one repeat per build. The next update starts afresh. Nothing is counted in a process and no clock decides.

## Admission

For each due chain: the capture, its decode into the routing plan's frames (`polis-routing-plan`), then one transaction that stores the capture once by its SHA-256, stores the admission manifest (the capture's digest, `math_tick`, T, the previous job and its output digest or none, the rule and its digest, k, the skipped updates, the code identity) and enqueues the job; its source id is `tick:<math_tick>;capture:<sha256>`.

The original capture is routing's own (`src/capture.rs`): one statement over the `math_main` row, on the worker's own read-only session, reading only the seven keys the routing plan reads (`group-votes`, `pca.comment-extremity`, `tids`, `meta-tids`, `comment-priorities`, `group-clusters`, and `base-clusters` as its ids and members). Each members list is replaced in the statement by a list of zeros of the same length, since the plan only counts them: no participant id leaves the database or is stored. The size limit measures exactly these keys. The decode reads the capture back from the bytes that are stored, as the run will.

The paired rule passes the in-conversation participant count with the component rows, using the sum of the base cluster sizes as a lower bound on the number of rows used to fit the map. Requiring at least n + 1 participants can therefore omit extremity too often, but can never include it on too few rows.

A capture the plan crate refuses, one over the size limit, or one the database cannot read (its statement runs out of 2 seconds, or the bytes are not what it reads; the reason names the SQLSTATE) is stored as a refused capture and is never read again: on the active chain's record; on the ended chain's record when the chain is due again only because the tick moved on (so repeated refusals add no chain and no queue job); and otherwise (no chain yet, a tick that went down, a new code identity) as a new chain stopped from the start.

## The run

`src/step.rs`, in the math worker's shape: read, release, compute, finish. The step reads its admission manifest and, from it alone, the stored capture by its digest and the chain's previous result by its job id and output digest (none for a chain's first job), each checked against the digest named. It never reads `math_main`, so Python's later updates change nothing. It then builds the plan (`polis-routing-plan`, the rules that crate builds) and writes its stored form (`routing-plan-stored/1`) with no connection, and reads that form back with the reader the web side uses before it is stored. The worker's finishing transaction writes it with the job's success, or not at all when the attempt lost its lease.

The stored form names the rule, its digest and the source id its draws name. The run record, the result's stored input (`polis-math.routing-run/1`, canonical JSON), names the rest: the capture's digest, source id, `math_tick` and T, the previous job and its output digest, the updates skipped, k, the storage convention and the code identity. Nothing stored names the time, the machine or the job itself, so the same inputs give the same bytes.

For `stored-weights/1` the step compares the reread plan with the admitted capture's `comment-priorities` before returning a result. A missing map differs from an empty object. The source, entry count, comment ids, `null` and `false` tags and every bit of each number must agree. This includes metadata and new comments with no votes. A mismatch records `routing_stored_weights_mismatch` and stops the chain without publishing a result or sending a notice. The check runs after the worker releases its read connection.

A restart reads the same capture even if the math row has since been replaced at the same tick. A replacement alone does not make a completed job due again. For `stored-weights/1`, the result's facts include the admitted capture's `math_tick` and `last_vote_timestamp` as JSON integers, along with `skipped_updates`, `weights` and `stored_map`.

## The program

`polis-routing-jobs` is the math worker's loop (`polis_queue_adapter::jobs::math::run_program`) with this step and this admission, in a process of its own: a routing weights job never waits behind a PCA job, and a math step that hangs cannot stop it. It claims and admits only kind `routing_weights`; `polis-jobs` has no step for that kind and refuses to start with it. The reaper and the sweeps of ended chains are the class's, so either program does them for both. After a job the loop waits as its pace says and admits again, without waiting for the poll interval, so in a surge a chain takes the newest update as soon as it is free.

Compose runs it from the Delphi image as the profile-gated `scores-worker` service ([docs/configuration.md](../../docs/configuration.md), Comment Scores Worker), beside the math worker and with its login. It is off by default: without `POLIS_JOBS_ROUTING_WORKER=1` it exits 0 before reading any other setting or opening any connection. That is its only switch. Its other settings:

- `QUEUE_DATABASE_URL`, `QUEUE_ENV`, `POLIS_JOBS_TRANSPORT` with its CA file and host allowlist, `POLIS_JOBS_PASSWORD_FILE`, the lease, heartbeat, reap and poll intervals, `POLIS_JOBS_MATH_STEP_MAX_SECONDS` and `POLIS_JOBS_DATABASE_PACE` (the wait after each piece of database work), as for `polis-jobs`. The login is the math worker's: one role granted both `polis_queue_executor` and `polis_math_worker`, any other refused. The class, kinds and stages are not settings here.
- `POLIS_JOBS_ROUTING_CONVERSATIONS`, the internal ids listed (required; never every conversation), `POLIS_JOBS_ROUTING_MATH_ENV`, the served math label, and `POLIS_JOBS_ROUTING_RULES`, one rule per line in its canonical text. For paired scores use the same rule text as the web services. Other rules that read base counts require an explicit count policy. Today's scores are `{"rule":"stored-weights/1","params":{},"terms":[]}`.
- `POLIS_JOBS_ROUTING_EVERY_UPDATES` and `POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES`, both optional.

### Checking deployment settings

`polis-routing-jobs --check-routing-settings` checks the worker alone with empty standard input. It accepts exactly one canonical `stored-weights/1` rule without a count policy or one supported `divisive-gic/1` rule. Both require every update. The command prints `routing settings ok` on success. A refusal prints `routing settings refused` followed by a fixed reason and exits with status 2.

An optional JSON array of seven strings compares the two reply settings with the worker. In order these are the vote rule, next-comment rule, math label, vote switch, next-comment switch, vote scope and next-comment scope. Both switches must be `1`, both rule texts must match the worker's canonical text, and the math label and scopes must agree. For `stored-weights/1` supply both scopes as the same comma-separated list of resolved numeric conversation ids. The check compares the full set with the worker's list. It opens no connection to resolve public codes. The paired check retains its public-code scopes.

### The notice

Once a job has committed as succeeded (a commit whose answer was lost and that turns out to have happened included), the program sends one `NOTIFY` on channel `polis_routing_weights_v1`: a statement and a transaction of its own, on the worker's connection. Its payload is `polis_routing_draw::chain::Notice`, the type the loader parses: the queue's environment, the conversation's internal id and the chain key, and no participant, comment or score. It is only a hint to read the chain's newest result, which every session can already see when it arrives.

A failed job, and one that lost its lease, send nothing; nor does one whose commit was still under way when the worker, cut off from it, had waited 35 s for it to end. A notice the database refuses (PostgreSQL refuses one when its notification queue is full), or one whose connection is lost, is one log line, and the job and its chain are as they were: the chain's next notice, or the read a loader makes whenever it connects, makes it good. (While that queue is full the job queue's own wakeup is refused too, so nothing new is admitted; every pass asks again.) A notice no loader would read is never sent: it is counted and logged as an error.

### Deploying: stop the old program, then start the new one

A new build and an old one must not run side by side. Each reads the other's results as made by another code identity, which makes a chain due again, so each supersedes the other's chain and computes the same update again, at every poll, for each listed conversation, for as long as both run. Nothing wrong is ever served (each result is a whole computation of that update), but every turn stores a chain and a result, and no rule here can end it: two code identities have no order, so neither build can tell that it is the older one. It ends when the old program does.

So: one container, recreated and never scaled, the old one stopped before the new one starts. Give it a stop grace period like its neighbours' (60 s): on SIGTERM the program finishes the job or the admission pass it is in, then exits 0. A job it is killed in is a lost job, and the next program does it again.

## How the participation path stays clear

Every read is a plain `SELECT` on the worker's own two read-only sessions (2 s statement timeout, 1 s lock timeout, reading as `polis_math_worker`; the due query's on the primary, since it reads small rows the worker has just written there, and the captures' on that same database, though the pool can open it elsewhere): `ACCESS SHARE` only, released before anything is decoded. Every write is on the queue's tables (through the queue's functions) and migration 000051's tables, which no vote, comment or next-comment request reads. Only the paired capture reads vote history.

## Why a crate of its own

`polis-api` depends on the `polis-jobs` package and must never reach a crate that computes routing weights (`ci/local/polis-api.sh`). This crate depends on both; `polis-api` depends on neither this crate nor the routing crates.

## Tests

`cargo test -p polis-math-routing` runs the unit tests. The database tests need a throwaway PostgreSQL 17 (`queue-rs/compose.yml`) and `POLIS_JOBS_TEST_DATABASE_URL`:

    cargo test -p polis-math-routing --features jobs-integration --test routing --test run
