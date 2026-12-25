# Local Rust queue adapter, shared acceptance cases, and the `polis-jobs` daemon

This crate holds two binaries. `polis-queue-adapter` (below, "Local Rust queue
adapter") is the one-shot `polis-queue/1` transport. `polis-jobs` (the last
section) is a daemon that runs Delphi jobs on the `polis-queue/2` contract. It
is off by default and nothing in compose, the deploy hooks or CI starts it.

This independent crate exercises `polis-queue/1` without changing the coordinator
or Python science package. It is a local, opt-in transport for the twelve public
queue RPCs on migration 000019. It runs no daemon, follows no artifact URI and
executes no science or provider request. The actual math bridge still polls
outside the queue. No stage, descriptor policy, schema, grant or deployment is
changed by this crate.

Every call validates its name, argument count and types before connecting, then
uses a fresh READ COMMITTED transaction under the restricted queue executor
login. UUIDs bind as UUIDs, priority as i16, counts as i32 and epochs as i64.
Replies retain decimal-string counters and the closed wire field sets. Direct
table/column grants or membership permitting entry to the owner role refuse the
connection. `NoTls` is restricted to literal loopback IPs. The same dev/test
namespace rule as the Python executor and an explicit flag exclude production.
The SQL hash is a repository compatibility pin, not live-catalog attestation.

`Completion::Unknown` carries a provisional reply when COMMIT does not report
success. There is no automatic retry, including no reissue of an uncertain claim.
Renew the exact claim token on a fresh connection, or retain it as unresolved.
An exact finalize token/digest can reconcile to `already_succeeded`. Another
attempt's success is not borrowed. The JSONL executable returns either `reply`,
`uncertain`, or a fixed `error` with optional SQLSTATE; it suppresses database
diagnostics and connection strings. Input lines are limited to 64 KiB. The DSN
and queue environment come from `QUEUE_DATABASE_URL` and `QUEUE_ENV`.

## Local campaign

Use a dedicated project and unused local port, and a Python environment with the
Delphi test dependencies. Keep the evidence directory fresh and outside the repo:

```sh
COMPOSE_PROJECT_NAME=p027-queue-example \
POLIS_RECOVERY_PG_PORT=56160 RECOVERY_PG_PORT=56160 \
QUEUE_PYTHON=/path/to/venv/bin/python \
QUEUE_EVIDENCE_DIR=/private/tmp/queue-example \
bash queue-rs/run-acceptance.sh
```

The script builds/tests/lints Rust, starts the isolated PostgreSQL 17 fixture,
runs the exact case inventory, rejects failures/errors/skips/omissions/duplicates,
and removes only its own Compose project, including volumes. Normal Delphi CI
does not collect this directory without `QUEUE_ACCEPTANCE_URL`; an explicit
campaign with missing prerequisites fails. The runner does not mutate the existing
coordinator CI's historical inventory or evidence. It is not wired to hosted CI.

The shared Python tests drive the unchanged psycopg consumer and this Rust
transport against the same installed SQL and fixture recipe. Python enqueue is
a test-only producer calling the same fixed SQL and grant boundary; enqueue is
not added to the Python consumer. Both adapters use real PostgreSQL transactions.

| Contract seam | Local witnesses and negative controls |
|---|---|
| A1 | Four claimers, three lanes, 24 distinct live tokens; progress past a locked first row. Removing SKIP LOCKED blocks; barrier-controlled read/unconditional-update returns duplicate ownership. The weighted caller schedule is explicit in the test. |
| A2 | Actual nested PL/pgSQL claim plan via auto_explain, 10,000 terminal + 10,000 ready rows across lanes, no forced planner settings. Empty-lane equality-prefix probe; removing priority causes 10,000 unrelated rows to be examined. |
| A3 | Actual DB-time lease expiry, reap/reclaim, every stale heartbeat/release/fail/park/finalize seam, new owner succeeds. Removing ownership checks permits stale renewal. |
| A4 | Wire-level disconnect before and after actual claim/finalize COMMIT; independent durable-state observation; exact-token reconciliation. Real SIGKILL after finalize COMMIT and restart, wrong identity/digest denied. Reclaiming with a fresh attempt strands ownership; unconditional fencing loses exact-success recovery. |
| A5 | Enqueue COMMIT disconnects leave four complete records or none; key replay/conflict. A shared deliberately split producer algorithm leaves a durable partial run. |
| A6 | Older completion after newer, desired-run failure, exact repeat; prior pointer retained. Removing desired-generation policy incorrectly publishes a suppressed run. |
| A7 | Each language/profile performs 10,000 real heartbeat RPC transactions. Local profile: PG17, fillfactor80, one owner, autovacuum disabled, HOT ratio >=0.90 and <=100 dead tuples after observed explicit vacuum. Adding an expiry index produces zero HOT updates. These are local profile bounds, not production admission. |
| A8 | Exhausted budgets, 105-row parked cursor pass with a busy low ID and held heads, separate committed reaps, FK lookup plans over 10,000 retained runs/heads and referenced/unreferenced DELETE checks. Budget/index/reaper/per-job-commit controls expose their respective broken invariants. |

Faults alter only individual disposable databases. They never alter a migration
file or its recorded fingerprint. Bulk history fixture rows are generated locally;
they are not conversation data. The original descriptors are imported from the
existing frozen Python contract, including its compatibility spellings.

These transport/SQL cases do not certify an operational Rust scheduler, daemon
restart journal, measured production capacity or full A1–A8 admission. Native
weighted scheduling/reaper lifecycle remains a caller obligation; the existing
Python executor is unchanged. The D04 durable pending-operation catalog,
count/byte admission, protected-reference retention/cleanup and eventual real
math-stage admission require their separately reviewed schema/authority work.
No queue finalize occurs in the math bridge, so a restart between math COMMIT
and queue finalize cannot yet be a live queue integration witness.

## `polis-jobs`: the Delphi job daemon (off by default)

What it does, in plain terms: it takes one Delphi job at a time from the
Postgres queue, holds a lease on it (120 s, renewed every 30 s), runs the
unchanged Delphi script as a child process in its own process group, copies
the child's output lines into `polis_queue_logs`, and records how the attempt
ended. A job succeeds only when the child exits 0 *and* writes a valid output
manifest; the manifest's exact bytes are stored as the attempt's `manifest` log
row and its sha256 is what the queue records. If the job is cancelled, or the
lease is lost, the daemon kills the child's whole process group, waits until
the group is empty, and only then tells the database the process has exited.
The database never treats an expired lease as proof that a process stopped: a
job whose worker vanished stays parked until its exit is confirmed, either by
the daemon's restart journal or by an operator (who reads the identity from
`pd_job_view.last_attempt`).

What it needs to run: a database with migration 000019 and the `polis-queue/2`
migration 000023 applied (`polis_queue_install.contract_version` reads
`polis-queue/2`; otherwise the daemon exits 3), and a login that is a plain
member of `polis_queue_executor`. Neither is applied to any shared database by
this crate. 000023 is `server/postgres/migrations/000023_create_delphi_foundation.sql`,
sealed with its down script in `server/postgres/migrations/down/000023-files.sha256`;
`tests/foundation_migration.rs` checks the seal and the stage list without a
database, and a fresh container applies it at initdb like every migration.
Applying it to an existing database, production included, is the operator's
explicit step through `server/postgres/bin/apply-migration.sh`
(`docs/queue-substrate.md`): 000019 and then 000023, each in its own idle or
controlled writer window, because each creates foreign keys to
`conversations` and so holds `ShareRowExclusiveLock` on that table until it
commits, blocking every insert, update and delete of a conversation meanwhile.
The wrapper refuses unless the file matches its seal, the server is
PostgreSQL 17, the login has the rights, the queue tables are empty, no other
transaction is older than 30 s and the operator-measured free disk is above
5 GiB; it then sends `lock_timeout` 5 s, `statement_timeout` 60 s,
`transaction_timeout` 120 s and `idle_in_transaction_session_timeout` 30 s.

Two things the schema does not do: the per-scope guard row in
`delphi_job_guards` is held until safe explicit release (`pd_release_scope`,
which refuses while any job in the root's tree is unfinished, lacks exit proof
or has an open provider request; no guard is released automatically); and the
attempt logs this daemon writes to `polis_queue_logs` are direct `INSERT`s
under the executor's table grant, limited by the database per row only (1 MiB
a line; the per-attempt cap, `POLIS_JOBS_LOG_MAX_LINES` / `_BYTES`, is this
daemon's own buffer, not a database rule), with no retention
yet: nothing deletes or sweeps them.

**The input bundle (`POLIS_JOBS_INPUT_BUNDLE`, off by default).** With the
switch at exactly `1`, before a `delphi_full_pipeline` child starts the daemon
reads the rows that child's stages read from Postgres (the conversation row,
every comment, every report comment selection, the newest vote's `created`
and the `math_main` tick pair), in one read-only REPEATABLE READ transaction
with a 120 s statement timeout, on one connection opened with the child's own
`DATABASE_URL` under this daemon's transport rules and closed afterwards. It
writes them into `inputs/` of the attempt directory as the
`delphi-input-bundle/1` files (`schemas/delphi-input-bundle*-v1.json`; the
types are `polis-contracts/src/delphi_input_bundle.rs`, compiled into this
crate as `jobs::inputs::contract`), and the frame names the manifest under
`inputs.bundle` (path relative to the attempt directory, and its sha256). The
child then reads those files instead of Postgres
(`delphi/polismath/job_child/input_bundle.py`), and refuses the run if any
digest disagrees. If the read fails, the attempt fails with
`input_bundle_unavailable` (not permanent, so the queue may retry it) and no
child runs. No vote row is read, and no
pool the participation path uses is touched. With the switch off, nothing here
runs and the frame is byte-identical to before. The switch needs
`DATABASE_URL`, and the daemon refuses to start without it.

**Worker classes.** `POLIS_JOBS_WORKER_CLASS` (default `delphi`) says which
jobs this daemon claims; a worker sees only jobs of its class, by the SQL
contract. `delphi` runs the two Delphi stages (`delphi_full_pipeline`,
`delphi_narrative`, the scripts above) and starts on `polis-queue/2` or `/3`.
`large` runs one stage, `math_rebuild` (an oversized conversation's cold
rebuild on the large box, `delphi/scripts/math_poller.py --job` with the zid
in the frame; design `P-073 r2`), and starts only on `polis-queue/3`
(migration 000024, sealed in `down/000024-files.sha256`): on a `/2` database
it exits 3 naming the contract it needs. `POLIS_JOBS_STAGES` must be a subset
of the class's stages; a stage of another class is refused before any
connection (exit 2). A rebuild's admission carries a typed math config
(`staged_label`, `target_label`, `need_bytes`, `input_through_ms`, `binding`,
`source_commit`; `schemas/job-frame-v1.json`), which the daemon checks whole
before any child spawns (an admission without it is `math_config_invalid`,
permanent, no child) and carries whole into the frame, so the child checks
every key of it before it computes. A rebuild's output manifest lists no
DynamoDB outputs: its staged bundle is in Postgres under the staged label and
is named by the manifest's `inputs`. No deployment runs a large worker yet;
the math poller's job entry is a later change.

**The math worker (class `math_compute`, migration 000051; off).** A third
class, never a default: it is chosen only by `POLIS_JOBS_WORKER_CLASS=math_compute`
with `POLIS_JOBS_MATH_KINDS` (a list of `math_pca`, `math_kmeans`,
`math_repness`, `routing_weights`; any other name is refused), and it starts
only with its one switch, `POLIS_JOBS_MATH_WORKER=1` (without it the daemon
exits 0). It runs in its own mode (`src/jobs/math`): it claims through the
seven-argument `pq_claim` with its kinds, renews the lease with the same
heartbeat, runs each kind's step in process on its own thread (no child, no
file, no journal: the restart journal is never opened, and it runs with no
writable directory) under the kind's maximum
(`POLIS_JOBS_MATH_STEP_MAX_SECONDS`, `kind=seconds` pairs, default 900 s;
past it the attempt ends as failed and the process exits 4 so the step's
thread ends with it). It is light on the database it shares with the votes
(`src/jobs/math/pace.rs`): after each piece of its work there it waits
`POLIS_JOBS_DATABASE_PACE` times as long as that took (default 3: at most a
quarter of one CPU on average), with nothing due it asks every 30 s, and while
the database fails (a statement that runs out of its time included) the pass
ends there and it waits longer each time, up to 5 minutes. One pass begins
nothing more after 30 s of database time, and a conversation that fails is set
aside for a while so that the others go on. It finishes in ONE transaction on its own connection: the
`math_job_results` row, the manifest line the queue's finish reads (an empty
`outputs` list), then `pq_finalize`, committed only when it answers
`succeeded`, so an attempt that lost its lease writes nothing; a finish the
queue refuses ends the attempt at once. When the answer to that commit is lost,
the worker connects again and waits (at most 35 s) until the old transaction is
over, through the job's row lock, before it says whether the job succeeded
(`math::store::settle`); one that is still open then is `uncertain`, and what is
stored decides. A failed attempt ends with
`pq_end_attempt`; a dead job stops its chain with the reason, and every
reap tick cancels the queued jobs of any chain that has ended, so a cancel
that failed is driven again from Postgres. Admission (`math::store::admit`)
is one transaction: `pd_enqueue` (scope and product key `math:<job>`), the
chain record for a root, the admission row and the admission manifest,
stored by content; the unique keys of 000051 make two admitters of one
update one job. The caller names the job its manifest was built after
(none for a new chain); when the chain has moved on, the answer is `Stale`
and nothing is written. Every statement on the worker's math connection
carries the session's statement, lock and idle timeouts, and a connection
the server ended is replaced, never a reason to stop. Its login is one role granted both `polis_queue_executor`
and `polis_math_worker`; it refuses any other. `routing_weights` has no
step in this binary, so a worker given that kind refuses to start (exit 2):
that job runs on the same loop (`math::run_program`) in a program of its own,
`polis-routing-jobs` (`polis-math-routing/README.md`). Compose runs this
binary as the profile-gated `math-worker` service
([docs/configuration.md](../docs/configuration.md), Math Worker). Tests:
`tests/math_worker.rs` (with `--features jobs-integration`, as below).

**The PCA, k-means and representativeness steps** (`src/jobs/math/steps.rs`,
with `polis-pca-kmeans`). Each pass of the math mode runs the due query and
admission (`admission::pass`), then claims and runs one job. A step reads
only what its admission manifest binds (the update's stored capture, the
chain's previous result or the seed from Python's stored document, the
upstream job's result, each checked against its output digest) and the
votes up to T through the one votes reader, on the worker's connection in
bounded read-only transactions; then it computes on its own thread with no
connection: the PCA from the previous PCA's order and components; k-means
from the same update's PCA (the votes folded in its order) and its previous
state; representativeness from the same update's k-means, folded in the
PCA's order, with the update's moderated-out set (null as empty). k-means
and representativeness refuse (the job dead, the chain stopped) when their
votes identity differs from the upstream job's. Each output is the library's
stored form (`polis-math-state/1`, kept as `bytea`), and its input row is a
run record (`polis-math.step-run/1`) naming what it read, the votes identity
and the code digest (`steps::code_digest`: the SHA-256 of the source that
decides a stored byte). A rerun of a job gives equal bytes. Tests:
`tests/math_steps.rs` (also needs `POLIS_MATH_CHAIN_BIN`, the crate's
`math-chain` binary, which each step's bytes must equal).

**Each update compared with Python's, one log line** (`src/jobs/math/observe.rs`,
`src/math/compare.rs`). Right after a representativeness job's finishing
transaction has committed as succeeded (it is the last job of its update), the
worker compares the update's three stored results with the Python engine's own
document, as the update's stored capture holds it, and logs one bare-JSON line
on stderr, `"event":"math_shadow_observation"`. It runs whenever the math worker
runs; there is no switch of its own. It reads only the job tables, in one
bounded read-only transaction that ends before anything is compared, writes
nothing and keeps nothing; whatever goes wrong in it becomes a line and never
reaches the job, its chain or the loop. What each chain did before the update
(its seed, the updates since, the ones passed over, its last five updates'
facts) is carried in each PCA and k-means result's `facts` under `chain_past`,
built in memory when the result is stored from the history of the result the
job continued from, exactly as its step read and checked it, so the finish reads
nothing for it and the comparison reads it from the two rows it reads anyway
and from no older row. Nothing is ever rebuilt from older rows. `verdict` is one
of:

- `agrees`: the chosen k, the groups and base clusters (as sets of
  participants), the in-conversation set, the row and column orders, and the
  representativeness and consensus comments with their order, direction and
  counts are equal; the PCA's components and the cluster centres are within
  `1e-6 + 0.01 * |python|`, and the PCA's centre and the representativeness and
  consensus statistics, which are functions of integers, within
  `1e-6 + 0.0001 * |python|` (the bounds of `stepcompare.py` and
  `stagecompare.py` in `delphi/polismath/replay`);
- `agrees_at_seed`: the same at a chain's first update, where most of it was
  given: the chain had just started from Python's document of that same update.
  It is not evidence that the engines agree;
- `seed`: nothing differs at a seed completed after Python updates the chain
  passed over: there the PCA and k-means results are Python's document of that
  update, stored intact, so their being equal is a copy. The chain computes from
  the next update on, with no window; its k-means lines all name
  `alternatives_unseeded` (the groupings of the k not chosen and the smoother's
  count are not in a document), which explains k, the groups and what follows
  from them and nothing else, so a `differs` in any other field there is
  judged, whatever other reason holds. On such a chain no line says `agrees`:
  where nothing differs it says `agrees_in_part` (judged: the fields no reason
  in `window_reasons` covers were compared and equal, the others were not
  judged), or `equal_unjudged` (not judged) when a reason covers every field
  compared. k, the groups and their centres are judged only on a k-means
  chain that started cold: at the first update of a source the math job
  daemon was told computes it directly from empty state (only the controlled
  replays declare it; in production nothing is declared, so no chain is cold,
  since a row numbered 0 may hold a promoted computation from restored
  state), bound to its PCA chain's first job, no reseed. Every other start (a
  first chain from a source not so declared, a first chain begun later, a chain seeded again as parted
  or rebuilt or because its history was not whole, a k-means chain begun after
  its PCA chain's first update) names `alternatives_unseeded` on every k-means
  line too, from its own fact `reseeded_warm`: its seed is Python's document
  of a running state, which lacks the same two things; it re-ran its own
  update, so the window after it is as before. Two more reasons are read exactly so, and only for k, the groups
  and their centres, when the chain cannot prove it has no gap behind it:
  `gap_not_found` (a k-means chain started after its PCA chain's first update,
  whose PCA root's admission was not found within the bounded read of it, never
  read as no gap) and `other_code` (a result compared, or one the chain
  descends from since this build last seeded it, was stored by other code, or a
  k-means chain's first job was admitted otherwise than this build admits it,
  or a PCA or k-means job continued from a result with a missing update after
  it, whatever its code digest and skip count, until this build seeds the
  chain again);
- `differs_in_window`: something differs and `window_reasons` explains each
  difference: the chain was seeded, or seeded again, at most four updates ago;
  its row order was not Python's; it passed over Python updates; and so on. A
  reason explains only what it can cause, for as long as it can cause it. The
  table of reasons and the fields each explains is in `src/math/compare.rs`;
- `differs`: a difference no reason explains; `unexplained` names the fields;
- `not_compared`: `reason` says why.

A carried history is whole when it has no mark and a known root tick. When the
result a job continued from carries none (it was stored by a release before
histories were carried: mark `not_carried`), or one that does not parse
(`unreadable`), or one with a mark (carried on: `not_carried`, `unreadable`,
and `read_failed`, `history_cut` and `over_budget`, which an earlier build of
this wrote), the result is still stored, with the mark. The worker logs one line
saying so once the result is stored and only where the mark is new, and the
comparison reads that chain as inside its window: `window_reasons` includes
`history_incomplete`, the update is not judged, and `updates_since_seed` and
`skipped_since_seed` are null. The same holds when the comparison reads a
result with no carried history at all. Building the history never fails the
job and adds no statement to its finish.

**A chain is continued only from a whole history.** When a PCA or k-means
chain's newest result does not carry a whole history and a newer update is due,
the due rule supersedes the chain and admits a root for that update, by the path
it takes when Python's tick goes down (a new PCA root is a new k-means key, so
the k-means and representativeness chains are replaced at their next update; a
k-means chain re-seeded alone keeps its key). So in the release that carries
this, each listed conversation's affected PCA or k-means chain is seeded again
when a newer update is due for its own due source; the five-result `seeded`
window begins at that actual re-seed (that update and the four after it are not
judged). A job admitted before the release and finishing after it stores
`not_carried` only when it is a successful PCA or k-means continuation whose
bound predecessor lacks `chain_past` (a pre-admitted root can start whole, a
continuation can inherit a whole or already-marked history, and
representativeness writes no `chain_past`); once an active PCA or k-means
chain's newest result carries an incomplete history, it is seeded again at its
next due update.

**What `agrees` does not say.** The line covers 15 fields, not Python's whole
document. The comment priorities, the group votes, the group-aware consensus,
the vote counts and the comment projection and extremity are not compared, so no
number of these lines says that Rust can write the whole document. And a k-means
assignment that hangs on the last bit of a distance can go either way in the two
engines: that is a `differs` with no reason. The rest of what the comparison
cannot tell is in the notes of `src/math/compare.rs`.

Beside the verdict: `judged`, 1 for an update that counts as evidence (`agrees`
or `differs`, at least one update after the seed, `window_reasons` `none`) and 0
for every other; the PCA chain's root job (`chain`), the root job of the
conversation's oldest PCA chain (`first_chain`, which stays the same when a
chain is seeded again) and this job (`job_id`); the update's `math_tick`, the
steps' code digest (`code`), the updates since the seed and the ones passed over
(an import raises Python's tick too and is counted among them), k for each
engine, `<field>_equal` for every field (null when there was nothing to compare)
and `<field>_max_diff` for the floats, counts of participants placed
differently, and how long reading and comparing took. Never a participant, a
comment, a vote, a coordinate, a text or the conversation. An update whose chains
were replaced before its representativeness ran has no line; that is expected
just before a re-seed.

In CloudWatch Logs Insights, the lines by verdict and reason:

```
filter event = "math_shadow_observation"
| stats count(*) as updates, count_distinct(chain) as chains by verdict, window_reasons
| sort verdict asc, updates desc
```

Every `differs` line:

```
filter event = "math_shadow_observation" and verdict = "differs"
| fields @timestamp, first_chain, chain, job_id, math_tick, code, unexplained, differing, window_reasons, updates_since_seed, skipped_updates, skipped_since_seed, k_rust, k_python, participants_in_another_group, participants_in_another_base_cluster, participants_in_one_in_conv_only, pca_center_max_diff, pca_comps_max_diff, base_centers_max_diff, group_centers_max_diff, repness_stats_max_diff, consensus_stats_max_diff
| sort @timestamp asc
| limit 10000
```

The updates not compared, by reason:

```
filter event = "math_shadow_observation" and verdict = "not_compared"
| stats count(*) as updates by reason
```

How far each chain got after its seed. A conversation updated in bursts appears
here as many short chains:

```
filter event = "math_shadow_observation" and verdict != "not_compared"
| stats max(updates_since_seed) as reached, count(*) as updates by chain
| sort reached asc
```

Which conversations have never had a judged update: the rows with
`judged_updates` 0, which come first. One row is one conversation. A conversation
with no line at all has no row, so the rows are counted against the list in
`POLIS_JOBS_MATH_CONVERSATIONS`; a row with no `first_chain` is the lines whose
read failed before it:

```
filter event = "math_shadow_observation"
| stats sum(judged) as judged_updates, count(*) as updates, count_distinct(chain) as chains, max(updates_since_seed) as reached by first_chain
| sort judged_updates asc, updates desc
```

Tests: `tests/math_observation.rs` (with `--features jobs-integration`).

**When the PCA, k-means and representativeness chains are due**
(`src/jobs/math/due.rs`, `src/jobs/math/admission.rs`; called by the math
mode's loop on every pass). Only the conversations listed in `POLIS_JOBS_MATH_CONVERSATIONS` (empty
or unset: none, never all), under the served label `POLIS_JOBS_MATH_ENV`.
One read-only snapshot over stored rows decides what is due: PCA when
`math_main.math_tick` is above the chain's newest admitted or refused tick
and its newest job has succeeded (so a surge leaves one job in flight; the
chain then has no job for the updates in between, and since Python's k-means
starts each update from the one before, the admission of the next update
supersedes the chain as parted and starts a new one from that update's seed
instead of going on, for a k-means chain that would pass over an update as
for a PCA chain; that first job stores Python's document of its update as its
result, computing nothing for it, and the chain computes from the next update);
a dead or cancelled newest job
stops the chain and the next tick starts a new one from that update's seed;
a lower tick supersedes the chain. k-means and representativeness follow the
newest result under the active upstream chain's root, and their chain keys
name that root, so a new upstream chain supersedes them. Admission is one
transaction: the PCA job's capture is taken inside it, the k-means and
representativeness jobs are bound to the upstream job's update, output
digest and stored capture, and the manifest (`admission::Manifest`) names
all of it. A capture that is no longer stored stops the downstream chain
with the reason `capture not stored`, on its record. A chain's newest job
is found by index lookups, never by reading the chain; one conversation whose
rows cannot be read in time is skipped for that pass and reported, never the
others; active chains admitted under another label are left alone. Tests:
`tests/math_chains.rs`.

The math worker keeps every result by default. Leaving
`POLIS_JOBS_MATH_KEEP_RESULTS` unset, empty or `all` disables removal.
Set it to a number from 1 to 100 to keep that many recent results per
listed conversation and math kind. With `1`, the last successful result
stays until its replacement succeeds. See [Math Worker](../docs/configuration.md#math-worker).
When a pass commits removals, its `retention conv=…` line ends with
`committed_whole_job_ids_with_result=[…]`,
`committed_whole_job_ids_without_result=[…]` and
`committed_result_only_job_ids=[…]`. The first lists jobs removed together
with one result matching the expected digest. The second lists jobs removed
without deleting a result, whether or not one was ever stored. The third
lists jobs whose matching result alone was removed. Each list gives job IDs
in removal order, separated by commas, with `[]` for an empty list. If the
pass stops early, only IDs from committed removals appear.

**Scope release.** `pd_enqueue` holds one guard per scope until an explicit,
safe release; nothing released it, so the first terminal job occupied its
conversation forever. The daemon now releases it: after a terminal reply
(succeeded, dead, cancelled) for an attempt whose exit it proved, including
the journal-recovery and reaper paths, it reads the scope from `pd_job_view`
(`scope_key`, polis-queue/3) and calls `pd_release_scope`, which re-checks
every condition (every job of the root's tree terminal, every exit proven, no
open provider request) and refuses otherwise. One transition says what
happened (`scope_released`, or `scope_held` with the reason; `scope_unknown`
on a `/2` database), and the readiness line counts `released_total`. Terminal
status alone releases nothing. The poison latch is the contract's: three dead
jobs of one scope under one code image make the next admission `poisoned`.

Configuration is by environment; `POLIS_JOBS_ENABLED` must be exactly `1` or
the daemon exits 0 at once. Transports: `tls` (default; CA file and exact host
allowlist required), `local` (Unix socket, must be chosen explicitly) and
`loopback` (literal 127.0.0.1/::1 only). `POLIS_JOBS_JOURNAL_DIR` must be a
writable directory that survives container re-creation (exit 2 otherwise).
Exit codes: 0 disabled or clean shutdown, 2 configuration refused, 3 contract
missing.

The child sees `DELPHI_JOB_ID`, `DELPHI_RUN_ID`, `DELPHI_ATTEMPT_ID`,
`DELPHI_LEASE_EPOCH`, `DELPHI_STAGE`, `DELPHI_PHASE`, `DELPHI_OUTPUT_MANIFEST`
and `DELPHI_FRAME`, never the queue DSN. Before a provider batch is submitted
the child writes `provider_intent.json`; the daemon records it with
`pd_provider_intent`, and only after that commits writes `provider_intent.ack`
(`{schema, request_id, intent_sha256}`). Schemas: `schemas/`.

Lines on stderr: one bare-JSON `polis_jobs.transition/1` per state change, and
every `POLIS_JOBS_READINESS_SECONDS` a readiness line
`polis_jobs readiness/1 role=worker progress=<idle|running|draining|degraded> {json}`
with claimed/finalized/failed/parked/fenced/poison/exit_unconfirmed totals.

Tests: `cargo test` runs the unit tests. The integration tests need a
throwaway PostgreSQL 17 on a loopback port and the feature flag:

```sh
COMPOSE_PROJECT_NAME=p077-jobs-example POLIS_RECOVERY_PG_PORT=56170 \
  docker compose -f queue-rs/compose.yml up -d --wait
POLIS_JOBS_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:56170/queue_acceptance \
POLIS_JOBS_TEST_PYTHON=$(command -v python3) \
  cargo test --manifest-path queue-rs/Cargo.toml --features jobs-integration -- --test-threads 4
COMPOSE_PROJECT_NAME=p077-jobs-example POLIS_RECOVERY_PG_PORT=56170 \
  docker compose -f queue-rs/compose.yml down -v
```

They apply the repository's 000000–000022 chain to one template database
(`jobs_base`, the "contract missing" shape), the repository's 000023 on top
of it to another (`jobs_v2`) and 000024 on top of that to a third (`jobs_v3`,
the large class), then run real daemon processes against copies of them with
a generated fixture child (`tests/fixtures/fake_delphi`) in place of the
Delphi scripts and the math poller's job entry.
