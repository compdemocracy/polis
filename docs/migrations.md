# Database migrations

Deploy the schema before replacing application services. Every deployment uses
`polis-migrate deploy`; the API refuses startup if a required file is pending,
history is missing, or a recorded checksum disagrees with the release.
PostgreSQL 17 or newer is required. Keep a tested backup/restore procedure.

Build once from the repository root (or use the release's migration image):

```sh
cargo build --locked --release --manifest-path queue-rs/Cargo.toml -p polis-migrate
export PATH="$PWD/queue-rs/target/release:$PATH"
# Set DATABASE_URL through your usual secret environment; never put it in argv.
polis-migrate apply
polis-migrate check
```

The image requires no local Rust installation:

```sh
docker build -t polis-migrate:local -f queue-rs/polis-migrate/Dockerfile .
docker run --rm --network host --env-file .env polis-migrate:local apply
```

Use the database's actual network when it is inside Compose instead of the host
network. `POLIS_MIGRATIONS_DIR` or `--dir` selects the release's SQL directory.
TLS validates the certificate and hostname. The runner and API images include
a checksum-pinned public RDS CA bundle (official global truststore, retrieved
2026-10-14; SHA-256 `90a6f1a7978a1b1b096dca6c57511ca48d3b8cf052f8e704baf358f34ea2f21b`). `POLIS_MIGRATE_CA_FILE` supplies a
private PEM CA bundle (mount it into the container). Standalone Node startup
uses `NODE_EXTRA_CA_CERTS` for a private/RDS CA; standalone Rust uses
`POLIS_MIGRATE_CA_FILE`. For a disposable local
network only, a URL with `sslmode=disable` plus
`POLIS_MIGRATE_ALLOW_PLAINTEXT=local` permits Docker service DNS; loopback and
local sockets can use `sslmode=disable` without that variable. Never use this
local setting for a remote production database.

New Docker volumes run the same binary from `server/Dockerfile-db`. Existing
volumes do not rerun initialization: invoke `apply` before starting the new app.
The CodeDeploy hook invokes `deploy` (catalog-checked first adoption, apply, check)
before replacing containers. See the mandatory two-release transition in
[the upgrade guide](upgrading.md). Direct `apply` still refuses unadopted databases.
`server/bin/run-migrations.sh` delegates to the binary; the old Clojure entry
point delegates to that shell command. Neither replays every file anymore.

## One-time adoption of an existing database

An existing database without history is deliberately refused by `apply`.
Never replay `000000_initial.sql` on it. Use the known migration records and
inspect its schema to choose an explicit upper bound, then reconcile:

```sh
# Example: the legacy schema through 000022, without the dormant queue.
polis-migrate reconcile --through 000022
polis-migrate apply
polis-migrate check
```

The bound is not evidence of application. Every selected file must pass its
catalog postconditions in `server/postgres/migrations/adoption/`: enduring
initial tables/columns, renamed columns, unique and foreign-key constraints,
new columns/types/defaults, removed objects, the vote-update rule, and valid
index definitions. The exact [legacy variants](migration-legacy-contract.md) include six named
math `json` payloads and bounded type/column alternatives; unrelated types are refused. The missing queue migration 000019 is a recognized
hole **only when no queue/foundation tables or functions exist and no old
history row claims it**. The example adopts 000000–000018 and 000022 as ADOPTED;
`apply` then installs only 000019, 000023, 000024 and 000027. No vote data is inspected
or changed by reconciliation.

Adoption is atomic: any failed postcondition leaves the old history untouched.
It records observation time and the checksum of the source being reconciled,
not a fictional historical execution date. If the 2021 `migrations(name,
completed_at)` table exists, its timestamps (including duplicates) are retained
in each row's `legacy_completed_at` array after all catalog checks pass. Unknown
or renamed legacy filenames stop for review; they are never silently replayed.
Already installed queues use their existing /1, /2 or /3 catalog verifiers,
including definitions/privileges and recorded installed catalogs. A matching
install row alone is insufficient. Select the actual upper version (for example
`--through 000024` for a previously initialized /3 Docker database). A partial
queue, later bound without a contract, unknown historical filename, or the
unreleased `schema_migrations` ledger stops for review. Never mark those by hand.

## History and failure behavior

`public.migrations` is the sole applied-history table. It records filename,
SHA-256 of the unmodified SQL source, APPLIED or ADOPTED, observation time/actor,
and any preserved legacy timestamps. Runtime roles need SELECT only, granted
on this metadata table; the deployment role needs the privileges required by
the actual migrations (including role administration for the queue).

A database advisory lock serializes runners on the same connection across
per-file commits. A second runner waits up to five minutes, then reads the
committed history. Each ordinary file and its APPLIED row commit in one transaction.
Concurrent index files and the two
000022 index builds are the explicit autocommit exceptions described below.
An optional historical outer BEGIN/COMMIT pair is removed; any other top-level
transaction control is rejected. Dollar-quoted function bodies stay intact.
SQL errors abort the file. Earlier successfully committed files stay applied.
Lock waits are bounded (five seconds for DDL), with five-minute statement and
transaction ceilings and a thirty-second idle-transaction limit. Existing SQL
may set tighter timeouts. No automatic destructive down migration runs.

If the connection is lost at commit, the result can be unknown. Reconnect and
run `check`/`apply`: committed history is authoritative. Do not infer rollback
from a transport error. Restore changed historical files instead of editing
history to bypass checksum failures.

For the exact released 000022 source, `apply` preflights both index identities,
then builds each missing watermark index with `CREATE INDEX CONCURRENTLY` in
autocommit, while retaining the same migration advisory lock. This is the normal
path on fresh and large populated databases. Valid existing indexes are checked
and preserved without rebuilding. The original SQL then rechecks both exact
index definitions in the transaction that records APPLIED. Its raw SQL checksum
is unchanged; changing that source requires review of this execution contract.

An interruption can leave a valid first index, or an invalid index from a failed
concurrent build, without a migration history row. Rerunning `apply` reuses valid
indexes and builds only missing ones. It refuses invalid or conflicting objects
before building either index. Inspect an invalid index first; if it is the exact
interrupted watermark index, explicitly drop that index with `DROP INDEX
CONCURRENTLY public.<the_named_index>` in autocommit, then rerun `apply`. The
runner never drops a preexisting index automatically. A differently defined
same-name object requires a reviewed resolution, not that drop instruction.
If history recording fails after both builds, both valid indexes remain; retry
records their checked state without rebuilding. Concurrent builds have the
same bounded statement/lock timeouts; a timeout is not a success receipt.

### Concurrent index file header

New files containing only concurrent index builds opt out of the ordinary file
transaction with `-- polis-migrate: concurrent-indexes` in the leading line-comment
header. The runner accepts only `CREATE INDEX CONCURRENTLY IF NOT EXISTS name ON
[public.]table (column, ...)` statements: simple lowercase identifiers, ordinary
btree columns, no expressions, predicates, options, transaction control or other
SQL. Each build is a separate autocommit statement, on the same connection under
the migration advisory lock. The runner restores the session's 5 s lock wait and
5 min statement and transaction budgets before the file, even if a previous file
changed them. These apply to each build; there is no aggregate file timeout.

All named objects are checked before building any index. Exact valid definitions
are reused; a conflicting or invalid object refuses the file. As with 000022,
inspect a failed build, explicitly `DROP INDEX CONCURRENTLY public.<name>` only
if it is the expected interrupted index, and rerun. `IF NOT EXISTS` alone would
silently accept an invalid index and is not the validity check. The runner never
drops an index automatically. After all builds, catalog validity is checked again
in the transaction that records APPLIED. A failed history write leaves the valid
indexes for the next run. Ordinary files retain atomic SQL/history semantics.

Migration 000043 adds `votes(zid, created)`, `comments(zid, created)` and
`comments(zid, modified)` for derived activity reads. Existing `votes(zid, pid)`
already serves participant vote counts. The three builds take SHARE UPDATE
EXCLUSIVE on their tables, compatible with ordinary INSERT/UPDATE/DELETE and
SELECT; competing schema work and long snapshots can delay a build until its
budget fires. No stored value, function or application SQL changes. It applies
at the next deployment and is additive beside the previous application.
Reversal, if required, is an explicit concurrent drop of those three indexes;
it removes only the read acceleration and never restores or changes data.

## Release contents and new migrations

`server/postgres/migrations/release.txt` explicitly selects every required file.
The Rust runner and Node startup gate use the same manifest; Docker initialization
uses that runner. A new top-level numbered SQL file must be selected or held,
otherwise startup/apply refuses it. Missing files, duplicate numbers or entries,
symlinks, and release/hold overlap refuse. Adding a file cannot silently extend
the release. Numbered source checksums remain unchanged.

This release contains M0–M19 plus M22/M23/M24/M27. M4/M5/M7 are deprecated
observation-only entries. They never execute through `apply`: their named
removed objects must already be absent, then an ADOPTED receipt is recorded.
Any retained target stops before apply mutates schema/history; arrange a separate
reviewed upgrade for that deployment. Existing valid APPLIED receipts are kept.
Fresh bootstrap already omits their targets and gets three ADOPTED receipts;
it executes 21 files. No historical execution date is invented.

M20 (draft journal), M21 (held coordinator), M25 (vote convention) and M26
(retention) are excluded from the forward path. M21 stays in `held.txt`; the
other files are not shipped by this branch. An added unclassified copy refuses.
The selected legacy upgrade adopts M0–M18/M22 and applies **M19 → M23 → M24 → M27**.
A deployment missing M22 instead builds its indexes concurrently between M19
and M23. Archives, down scripts and unflip files never enter this manifest.

Read [the release map](migration-release-map.md) for historical source/release
provenance and [upgrade notes](migration-upgrade-notes.md) for each supported
deployment shape. Semantic versions that were never assigned remain explicitly
unassigned; source shipment does not establish database execution.

Merging a required migration means it runs at the next deployment. Review its
compatibility with the still-running previous application, locking, privileges,
data effects and reversal/restore plan at merge time. Update these public
upgrade records in that change. The manual sitting and client stage/unstage
steps are retired; no separate staging ceremony is required.

## Forward compatibility

A release may run beside migrations it does not list: after a rollback to an
earlier release, or on a box still on the previous release while a rolling
deployment of a migration release reaches the other boxes. Whether that is safe
is declared once, per migration, in `server/postgres/migrations/compat.txt`:

```text
<migration file> <additive|breaking>
```

One line per migration, one space, `#` comments, numbers in order. `additive`
means a release that does not list the migration still runs correctly once it
is applied; `breaking` means it does not. Every name must be in `release.txt`
or `held.txt`. A new migration adds its own line beside its `release.txt` line,
with its evidence in the pull request; every later release keeps every line.

An earlier release cannot read a later release's files, so the declaration
travels in the database. `polis-migrate apply`/`deploy` records it in the
nullable `compat` column of `public.migrations` when it applies a migration,
and fills it for already-applied migrations of its own release on every deploy.
A history table made by an earlier runner gains the column on the first deploy
of a release with this rule (one `ALTER TABLE`, under the migration lock, only
when the column is missing). Recorded declarations only tighten: `additive` can
become `breaking`, never the reverse; a release that says `additive` for a row
recorded `breaking` logs `declaration kept`.

Both the runner (`check`, `apply`, `deploy`) and the API startup gate apply one
rule to a history row the release does not select:

- same file as a held migration: the checksum must still match;
- same number as one of this release's migrations under another name: refuse;
- recorded `additive`: tolerated and logged
  (`tolerating <name>: applied by a release that declared it additive`);
- recorded `breaking`, or no declaration (an earlier runner, or a line missing
  from `compat.txt`): refuse (`history names migration absent from this release`).

This release's own migrations are still required, and checksum-verified, as
before. `apply` never runs this release's pending SQL after a tolerated newer
migration; that order is refused before any change. The rule only helps
releases that contain it: a release built before it refuses every newer row.

Declarations for 000019–000060 (the older code is the release just before each
migration, as recorded in `release.txt` history):

| Migration | Declared | Evidence |
|---|---|---|
| 000000–000018 | breaking | Predate the runner; no release without them is deployed. Not evaluated, so fail closed. |
| 000019 queue | additive | Only new queue tables, roles, functions and grants; the code before it has no queue. |
| 000021 coordinator (held) | additive | Only new `polis_coordinator_*` objects with policies on its own tables; never applied by this release. |
| 000022 poll indexes | additive | Two btree indexes. |
| 000023 Delphi foundation | additive | Replaced queue functions and CHECKs only widen; the noop `/1` path and existing grants are unchanged; new columns are nullable or defaulted. |
| 000024 large class | breaking | Rewrites `polis_queue_install.contract_version` to `polis-queue/3` and narrows its CHECK; the earlier `polis-jobs` daemon starts only on `polis-queue/2` and exits. |
| 000027 job graphs | breaking | Rewrites the installed contract to `polis-queue/5`; the earlier daemon admits only `/2` and `/3` and exits. |
| 000028 Delphi results | additive | New result tables and functions; its trigger on `delphi_artifacts` acts only on payload keys the earlier release never writes. |
| 000029 graph stages | additive | Stage and kind CHECKs are strict supersets of 000027's; `pd_graph_admit` keeps its signature and only accepts more. |
| 000030 Delphi writers | additive | New writer tables and functions; `pd_finalize` keeps its signature and its earlier path unless a writer run exists, which only the new admission creates. |
| 000031 scoped result reads | additive | `delphi_result_current_rows` is redefined with the same columns, types, owner, options, grants and rows (compared row for row at 1.6 million rows and on adversarial bundle shapes); the new page functions and indexes are unused by the earlier release. The runner's `forward.py` tolerates it as additive. |
| 000038 comment embeddings | additive | New tables (`delphi_embedding_models`, `delphi_comment_embeddings`, `delphi_embedding_sets`) and `pd_embedding_*` functions only (rows and sets are deleted only through the owner-only `pd_embedding_prune`); no existing object is redefined and no current reader or writer calls them. Numbers 000032–000037 are reserved for other drafts, so 000038 depends on none of them and may apply before them. Reversal (only while no embedding is stored): `down/000038_drop_delphi_comment_embeddings.sql`. The runner's `forward.py` tolerates it as additive. |
| 000039 clear conversation download keys | additive | Data-only: `UPDATE public.zinvites SET uuid = NULL WHERE uuid IS NOT NULL`. No object is redefined; the `uuid` column stays nullable (000009). Every reader tolerates NULL — `conversationUuid` mints on demand, `getZidForUuid` returns not-found for a cleared key, and new conversations still receive a fresh uuid at creation — and no reader in server, queue-rs, delphi or math expects a non-NULL uuid, so an earlier release runs correctly beside it. The UPDATE takes ROW EXCLUSIVE and per-row locks only, which do not block the participant path's `SELECT`s on `zinvites` (resolved by zinvite code, never uuid). Reversal is impossible: the keys are not stored; `down/000039_restore_zinvites_uuid.sql` is a documented no-op and owners re-mint through the owner-gated route. |
| 000041 Delphi run record | additive | One new read function, `pd_run_record(env, job)`: STABLE, SECURITY DEFINER with a pinned `search_path`, owned by `polis_queue_owner`, EXECUTE granted to `polis_queue_executor` only. No table, row, column or existing function changes and no table grant; nothing in the earlier release calls it, and its one reader (the polis-api run-record route) is off by default and hands back to Node when the function is missing. It takes no table lock. Number 000040 is reserved for another draft. Reversal: `down/000041_drop_delphi_run_record.sql` drops the function (it stores nothing). The runner's `forward.py` tolerates it as additive. |
| 000042 statement-number lock to commit | additive | `tid_auto` (BEFORE INSERT on `comments`) takes `pg_advisory_xact_lock` instead of the session lock `pg_advisory_lock`, on the same key, so a conversation's statement-number lock is held until the inserting transaction ends rather than released before it commits; `tid_auto_unlock` and its AFTER INSERT trigger are dropped. Numbering is unchanged (MAX(tid) + 1 per conversation, from 0, no gaps); no table, column, index, constraint or row changes. No code in the earlier release calls `tid_auto_unlock` or takes the lock; every writer lets the trigger assign `tid` and reads it back, so an earlier release inserts and numbers statements as before. Locks: `DROP TRIGGER` takes ACCESS EXCLUSIVE on `comments` until the file commits, waiting at most the 5 s `lock_timeout` for transactions already using `comments`; comment reads and writes queue behind it for that wait, once; on timeout nothing changes and the deploy can be retried. Reversal: `down/000042_restore_tid_auto_session_lock.sql` restores both functions and the trigger exactly as `000000_initial.sql` defines them (SHARE ROW EXCLUSIVE on `comments`, bounded at 5 s), and brings back the race this migration removes. The runner's `forward.py` tolerates it as additive. |
| 000043 activity indexes | additive | Three ordinary btree indexes only; no table, function, row or application SQL changes. Concurrent builds preserve ordinary participation writes. |
| 000044 participant-number lock to commit | additive | `pid_auto` (BEFORE INSERT on `participants`) takes `pg_advisory_xact_lock` instead of the session lock `pg_advisory_lock`, on the same key, so a conversation's participant-number lock is held until the inserting transaction ends rather than released before it commits; `pid_auto_unlock` and its AFTER INSERT trigger are dropped. Numbering is unchanged (MAX(pid) + 1 per conversation, from 0, no gaps), as is the `conversations.participant_count` update, whose row lock was already held to commit, so no join waits longer; no table, column, index, constraint or row changes. No code in the earlier release calls `pid_auto_unlock` or takes the lock; every writer lets the trigger assign `pid` and reads it back, so an earlier release joins and numbers participants as before. Locks: `DROP TRIGGER` takes ACCESS EXCLUSIVE on `participants` until the file commits, waiting at most the 5 s `lock_timeout` for transactions already using `participants`; participant reads and writes (votes, comments, nextComment, participationInit) queue behind it for that wait, once; on timeout nothing changes and the deploy can be retried. Reversal: `down/000044_restore_pid_auto_session_lock.sql` restores both functions and the trigger exactly as `000000_initial.sql` defines them (SHARE ROW EXCLUSIVE on `participants`, bounded at 5 s), and brings back the race and the held lock this migration removes. The runner's `forward.py` tolerates it as additive. |
| 000045 embed identity width | additive | Widens `page_ids.page_id` and `page_ids.site_id` from `varchar(100)` to `varchar(2000)`, retaining `UNIQUE(site_id, page_id)`. Increasing these limits is metadata-only in Postgres; a populated 10,000-row test retained both heap and index relfilenodes and identical contents. Earlier servers can read and write the same values. ACCESS EXCLUSIVE is held until commit, with a 5 s lock acquisition timeout. The down migration refuses any value over 100 characters before narrowing; it never truncates identities. |
| 000046 granite embedding model | additive | Data-only: one `INSERT` of `(2, 'ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384', 384)` into `delphi_embedding_models` (000038), the name a Delphi run records for that model at that revision truncated to 384 dimensions. No table, column, index, constraint, function, trigger or grant changes; model_id 1 and every stored embedding and set are untouched. No earlier release names the model, so it reads and writes under model_id 1 as before; an earlier Delphi that wrote under this name would find the row, and none does. The `INSERT` takes ROW EXCLUSIVE on `delphi_embedding_models` until commit (milliseconds), which conflicts only with SHARE and stronger locks that no reader or writer of the table takes; nothing on the vote, comment or next-comment path reads it. Reversal: `down/000046_remove_granite_embedding_model.sql` deletes the row only while no embedding or set is stored under model_id 2, with the row's immutability trigger disabled inside that one transaction and enabled again before commit. |
| 000047 graph admission allowlist | additive | One function replaced: `CREATE OR REPLACE FUNCTION public.pd_graph_admit` (000027, last defined by 000029), with the same signature, owner (`polis_queue_owner`), `SECURITY DEFINER`, pinned `search_path` and grants. Against 000029 the body differs in one line, the model allowlist: `graph_embed` also admits `ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384` (the name 000046 registers) and `graph_narrative` also admits `delphi-keyword-labels/1`. No table, column, constraint, index, type, trigger, row or grant changes. Every request the 000029 body admits is admitted with the same result. The earlier release calls the function only from its graph client (`delphi/scripts/job_graph_client.py`, used by the import scripts and by hand), with `sentence-transformers/all-MiniLM-L6-v2` or `legacy-dynamo-export/1`, so it runs unchanged; its stage runner refuses to execute a node declaring another model or newer code (`delphi/scripts/job_graph_stage.py`, `delphi/scripts/delphi_graph_stages.py`), so a graph admitted under the wider list fails as a job after a rollback and nothing else. Locks: replacing the function updates its `pg_proc` row and locks no table; measured on PostgreSQL 17.11, the transaction holds only ACCESS SHARE on its language and schema, ROW EXCLUSIVE on `pg_proc`'s TOAST table and index, and its own transaction id, for about 2.5 ms (median of 20; the 5 s `lock_timeout` bounds any wait). Sessions holding ROW EXCLUSIVE on `votes`, `comments`, `participants`, `conversations` and the graph tables, or that had just executed the function, did not delay it, and while it was open those tables took write locks without waiting. Nothing on the vote, comment or next-comment path calls the function. Reversal: `down/000047_restore_graph_admission_allowlist.sql` restores 000029's body exactly; graphs already admitted keep their rows. |
| 000048 Polis 2 permission table | additive | One new table, `delphi_entitlements`: `uid` integer primary key referencing `users(uid)` on delete cascade; `granted_at` bigint not null, default `now_as_millis()`; `granted_by` integer referencing `users(uid)` on delete set null; `source` text not null, CHECK in (`auth0_role`, `site_admin`). No existing table, column, index, constraint, function, rule or grant changes, and the file creates no function, trigger or rule of its own (the two foreign keys add PostgreSQL's internal referential triggers on `users` and on the new table). No earlier release names the table, so it runs unchanged beside it; the server reads it only when `POLIS_DELPHI_ENTITLEMENT` is `claim_or_db` or `db` (the default, `claim`, never reads it). Locks: the two foreign keys take SHARE ROW EXCLUSIVE on `users` until commit, measured on PostgreSQL 17.11 at 5 ms median and 9 ms at most over 40 runs. While it is held, reads of `users`, inserts into `participants` (whose foreign key points at `users`) and writes to `conversations` went on without waiting; inserts and updates of `users` (a new anonymous participant's account, a first sign-in) waited for the commit. The file sets `lock_timeout` to 200 ms, below the server's 500 ms lock bound on a first sign-in (`server/src/db/pg-query.ts`): while the file waits for its lock, writes to `users` queue behind it, and with the runner's 5 s a signed-in account's first vote sent in that wait was answered HTTP 500 and not recorded. With 200 ms, beside an open transaction writing `users`, the file gave up after about 0.2 s with nothing changed (no table, no history row), and a signed-in account's first vote, anonymous first votes and an existing participant's vote sent meanwhile were all answered and recorded (`server/__tests__/participation-pg/delphi-entitlements-migration.pgtest.ts`); the deploy then stops before any service is replaced and is run again. Nothing on the vote, comment or next-comment path reads the table. Reversal: `down/000048_drop_delphi_entitlements.sql` drops the table only while it has no row; dropping its foreign keys takes ACCESS EXCLUSIVE on `users` until commit (milliseconds), under the same 200 ms bound, and a refused down changes nothing. |
| 000049 topic map document family | additive | Data-only: one `INSERT` of `('Delphi_TopicMapDocument', '[["conversation_id", "S"], ["part", "S"]]')` into `delphi_result_catalog` (000028), the family a Delphi run stores its topic map under when `DELPHI_TOPIC_MAP_DOCUMENT=1` (off by default). No table, column, index, constraint, function, trigger or grant changes; every existing catalog row and stored result is untouched. No earlier release writes or reads the family, so it runs as before beside the row: the additive declaration is about the unused row. It does not hold once runs have stored maps under the family: an earlier Delphi image refuses the next run of a conversation whose previous results hold it, and an earlier Rust API refuses such a run's typed run record, so after `DELPHI_TOPIC_MAP_DOCUMENT` has been on, this release is the rollback floor for both, whatever the setting is now (`docs/configuration.md`, "Topic Map Document"). The `INSERT` takes ROW EXCLUSIVE on `delphi_result_catalog` until commit (milliseconds), which conflicts only with SHARE and stronger locks that no reader or writer of the table takes (`pd_result_insert_family` and `pd_result_mutate` read it; a family insert's foreign key locks the catalog row it names, FOR KEY SHARE, never the new one); nothing on the vote, comment or next-comment path reads it. The file sets `lock_timeout` to 200 ms, so on a conflicting lock it gives up with nothing changed and the deploy is run again. Reversal: `down/000049_remove_topic_map_document_family.sql` deletes the row only while no result batch holds the family. |
| 000050 derived jobs | additive | A derived job (one that reads a finished run's stored results and writes only what it adds) gets its own stage `delphi_derived`, worker class `derived` and kind `derived` in the closed CHECK lists of `polis_queue_jobs` and `delphi_jobs`, added `NOT VALID` (each list is a superset of the validated one it replaces, so no rows are scanned), plus `pq_stage_derived` binding stage and class. `pq_claim`, `pq_reap` and `pq_class_depth` admit the class; `pd_enqueue`, `pd_queue_binding` and `pd_writer_admit` admit the stage; each keeps its signature, owner, `SECURITY DEFINER`, `search_path` and grants and is otherwise unchanged. New `pd_derived_admit` (executor only): under a lock on a caller-made 64-hex key, returns the existing job for the key in any state, refuses with a one-word reason unless the source is a succeeded job of the same env and conversation with a sealed output, else admits through `pd_writer_admit` under scope `derived:<key>`, records the source in `delphi_job_inputs` and the key in `delphi_job_aliases` (primary key: the lasting uniqueness). No table, column or index; earlier daemons claim only `delphi`/`large`. A derived attempt needs no proof that its process exited (its inputs are stored and digest-checked; its only writes, put, seal and finalize, are fenced by owner, attempt, epoch and live lease), so for stage `delphi_derived` only: `pq_claim` does not wait on an unconfirmed old attempt, `pq_reap_one` ends an expired attempt as an ordinary retry (`lease_expired`, one attempt of the budget) instead of parking it `exit_unconfirmed`, `pq_end_attempt` takes no proof for fail, release or park and records none unless given (`confirm_exit` still requires it), `pd_release_scope` is not held by such an attempt, and `pd_finalize` does not require one. Each is 000023's body (`pd_finalize`: 000030's) with that stage condition added; every other stage keeps its exit-proof and provider checks exactly (a database test parks a full-pipeline job without proof through the same functions). Locks: ACCESS EXCLUSIVE on `polis_queue_jobs` and `delphi_jobs` until commit or rollback; queue readers and writers wait. The 5 s `lock_timeout` bounds each lock acquisition, not the whole file or how long an acquired lock is held. Adding the checks `NOT VALID` avoids scanning existing rows but promises no elapsed duration. The manual down restores validated checks, scanning both tables while holding those locks; its duration depends on table size and load. Reversal: `down/000050_remove_derived_jobs.sql`, refused while any derived job exists; it restores every function to its 000049 definition, byte for byte except a local variable name in `pd_writer_admit` and one comment word in `pd_enqueue` (a database test compares `pg_get_functiondef` of every public function with a database migrated to 000049). |
| 000051 computed jobs | additive | A computed job (one the math worker on the Delphi box runs in-process: it reads stored math and stored results and writes one result of its own) gets its own stage `math_compute`, worker class `math_compute` and `delphi_jobs` kind `math_compute` in the closed CHECK lists, added `NOT VALID` (supersets of 000050's lists; no row has the new values), plus `pq_stage_math_compute` binding stage and class. The computed kind itself (routing weights first; PCA and k-means later) is a name on the job's chain, checked by the worker, so a new kind or rule needs no migration. Four new tables: `math_job_chains` (one row per chain: env, conversation, kind, a 64-hex chain key, root job, state `active`/`stopped`/`superseded` with its reason, consecutive failures and newest failure reason, newest refused input; at most one active chain per env, conversation, kind and key by a partial unique index), `math_job_admissions` (one row per computed job: root, source id, previous job; unique on (root, source id) and on (root, previous job), so one source admits one job per chain and a job has at most one successor; the previous job must be in the same chain; the key to the previous job is deferrable and is deferred only by `math_job_delete`, to splice; any session may defer it, and it is then checked at COMMIT), `math_job_inputs` (stored inputs addressed by SHA-256, once per env, conversation and digest) and `math_job_results` (one row per succeeded computed job: chain key, root, order key, code digest, stored input, output and its SHA-256, and one index for the newest result of a chain). No key cascades. One view, `math_routing_weights`, declared `security_barrier`, exposing routing-weights results and their chain's state only. One function, `math_job_delete(env, job)`, deletes one finished computed job with its attempts, log lines, admission and queue records and refuses any other stage's job, an unfinished job, a job with a result, an active chain's root, a root with a later job, a job whose later job has not finished, and a job an input or a child still names. A middle job is spliced out (the later job's previous becomes the deleted job's previous), so the jobs between checkpoints can be deleted while their chain lives; a stopped chain's root goes last, with the chain's record. `pq_claim` gains an overload with a list of kinds; for class `math_compute` it claims only jobs of those kinds, of an active chain, whose previous job has succeeded; for every other class it calls the earlier signature, which is unchanged and still refuses class `math_compute`, so an earlier daemon claims no computed job. `pq_reap` and `pq_class_depth` admit the class; `pd_enqueue` and `pd_queue_binding` admit the stage; `pq_reap_one`, `pq_end_attempt`, `pd_release_scope` and `pd_finalize` give `math_compute` the exit-proof exemption `delphi_derived` has (the worker starts no process and its writes are fenced). Each is 000050's body with `math_compute` added beside `delphi_derived` or to the class list and nothing else; each keeps its signature, owner, `SECURITY DEFINER`, `search_path` and grants. Two new roles without login: `polis_math_worker` (`SELECT`, `INSERT`, `DELETE` on results and inputs; `SELECT`, `INSERT` on admissions; `SELECT`, `INSERT`, `DELETE` on chain records and `UPDATE` of their state columns only; `EXECUTE` on `math_job_delete`; `SELECT` of `env`, `job_id`, `stage`, `state` and `updated_at` of `polis_queue_jobs`, a table the file already holds locked; `SELECT` on `math_main` and `votes`) and `polis_routing_reader` (`SELECT` on the view only); the migrating login needs `CREATEROLE` only if they do not exist; an operator grants each to the login that uses it. No row, column or index of `votes`, `comments`, `participants`, `conversations` or `math_main` changes. Locks, measured on PostgreSQL 17 with 100,000 queue jobs seeded (`server/postgres/migrations/test_000051.sh`): ACCESS EXCLUSIVE on `polis_queue_jobs` held 2.4 to 2.8 ms (ten runs) and `delphi_jobs` locked 7.0 to 7.3 ms (first SHARE ROW EXCLUSIVE from the new foreign keys, then ACCESS EXCLUSIVE), until commit; Delphi queue claims, admissions and job-status reads wait for that time. With the transaction held open after its last statement, the migration held no lock on `math_main`, `votes`, `comments`, `participants` or `conversations`, and vote, comment and participant table locks (taken NOWAIT), an `UPDATE` of `math_main` and the next-comment reads all answered in under 3 ms. The 5 s `lock_timeout` bounds each acquisition. Reversal: `down/000051_remove_computed_jobs.sql`, refused while any computed job or any row of the four tables exists; it restores every function to its 000050 definition exactly and the CHECKs to 000050's lists, drops the new objects and each role the up created (a role that existed before is kept, with the up's grants revoked) (a database test compares `pg_get_functiondef` of every public function and the whole schema dump with a database migrated to 000050). |
| 000052 narrative role and prompt pack family | additive | One new role without login, `polis_narrative_api`, for the Rust API's two narrative routes (the export of a prompt pack and the import of a narrative), so those routes never use the API's shared login, which also serves the vote and comment shadows. Its grants and nothing else: `EXECUTE` on `pd_derived_admit` (000050), its only write; `SELECT` of `env`, `job_id`, `zid`, `status` and `output_manifest_digest` of `delphi_jobs` (a pack job's status and the digest of its sealed output, by job id); `SELECT` of `zid` and `owner` of `conversations`; `SELECT` of `uid` of `delphi_entitlements` (000048: whether the caller has a permission row, not who granted it, when or its source); `EXECUTE` on `pd_result_page` (000031), the existing paged read of served results. Through that last grant the role may read every stored Delphi result family of every conversation, not only the narrative and prompt pack families (the function takes the family, the conversations and the scope as arguments); that is intended, because those results are readable by anyone holding a report's link. No grant on `votes`, `comments`, `participants`, `users` or any other table or column; the migrating login needs `CREATEROLE` only if the role does not exist; an operator makes the login that uses it. One data row in `delphi_result_catalog`: `('Delphi_NarrativePromptPack', '[["conversation_id", "S"], ["section", "S"]]')`, the family a prompt pack (the exact instructions, comments and vote counts handed to a model for one section) is stored under as the output of its own derived job; it cannot share an existing family because a derived job's batch is served under its own scope and a reader with no configured scope reads every scope. Imported narratives need no row or grant: `pd_result_put_family` accepts any catalog family, fenced by owner, attempt, epoch and lease only. No table, column, index, constraint, function, trigger or view changes. No earlier release names the role or the family. Locks: the `INSERT` takes ROW EXCLUSIVE on `delphi_result_catalog` until commit (as 000049); the `GRANT`s change catalog entries only, and while the file's transaction is held open after its last statement (asserted still open, holding its catalog lock, after the last of these), vote, comment, participant and conversation writes take their locks `NOWAIT`, a conversation row updates and the next-comment reads answer (`server/postgres/migrations/test_000052.sh`). The same test applies the chain, the up and the down as a login that is not a superuser, as production does, and fails on any warning, since a `GRANT` or `REVOKE` that changes nothing only warns. The file sets `lock_timeout` to 200 ms, as 000048 and 000049, so on a conflicting lock it gives up with nothing changed and the deploy is run again. Reversal: `down/000052_remove_narrative_api_role_and_prompt_pack_family.sql`, run as the migrating login (from another login its `REVOKE`s only warn and its `DROP ROLE` fails, so it rolls back), refused while any result batch holds the family; it revokes every grant and drops the role only if the up created it (a role that existed before is kept, with the grants revoked); a database test compares `pg_get_functiondef` of every public function, the catalog and the whole schema dump with a database migrated to 000051. |
| 000054 narrative credentials | additive | Two new tables and one new role without login, for a conversation owner's own model API key, kept sealed so that Polis can run a narrative report with it. `narrative_credentials`: one row per key; `credential_id` uuid primary key (made by the CLI and also sealed inside the ciphertext); `owner_uid` integer not null, references `users(uid)` on delete cascade; `provider` text, a lowercase name (the allowed providers are checked by the application, not listed here, so adding one needs no migration); `sealed` bytea, the ciphertext only (1 to 8192 bytes), NULL once revoked and required while active (two CHECKs); `sealing_key_ref` text; `hint` text of one to four characters (a CHECK keeps any longer piece of a key out of it); `status` text, a lowercase name, not a list; `monthly_ceiling_cents` integer, US cents, positive; `created_at`, `status_at` timestamptz. `narrative_credential_events`: the append-only history, holding no secret; identity `event_id`; `credential_id` (no foreign key, so the history outlives the key); `uid` references `users(uid)` on delete set null; `event` and `actor` lowercase names; `job_id`; `provider_request_id`; `created_at`. No column holds a plaintext key. Deleting an account deletes its keys and keeps its events with no account named. `polis_narrative_worker` (no login; an operator grants it to the narrative worker's login): `SELECT` on `narrative_credentials`, the ciphertext included, `UPDATE` of `status` and `status_at`, `INSERT` on the events. `polis_narrative_api` (000052) gains `INSERT` on `narrative_credentials`, `UPDATE` of `status`, `status_at` and `sealed` (so revoking sets the ciphertext to NULL), `SELECT` of every column except `sealed`, and `INSERT` on the events. No role may update or delete an event. No existing table, column, index, constraint, function, trigger, rule, view or row changes; the file creates no function, trigger or rule (the foreign keys add PostgreSQL's internal referential triggers). No earlier release names the tables or the role. Locks: the two foreign keys take SHARE ROW EXCLUSIVE on `users` until commit (milliseconds), as in 000048. While the file's transaction is held open after its last statement, vote, comment, participant and conversation writes take their locks `NOWAIT`, a participant is inserted, a conversation row updates and the next-comment reads answer; a write to `users` (a new anonymous participant's account, a first sign-in) waits for the commit (`server/postgres/migrations/test_000054.sh`). The file sets `lock_timeout` to 200 ms, as 000048 and for the same reason: beside an open transaction that wrote `users`, the same test shows the file giving up with nothing changed (no table, no role, no history row), so nobody waits longer than that, and the deploy is run again. The same test applies the chain, the up and the down as a login that is not a superuser and fails on any warning. Reversal: `down/000054_drop_narrative_credentials.sql`, run as the migrating login, refused while either table holds a row; it drops both tables and the role if the up created it (a role that existed before is kept, with the up's grant revoked); dropping the foreign keys takes ACCESS EXCLUSIVE on `users` until commit (milliseconds, 200 ms bound); a database test compares `pg_get_functiondef` of every public function and the whole schema dump with a database migrated to 000052. Number 000053 is reserved for another draft. |

So a rollback to a release with this rule that lists 000027 starts beside
000028–000031, 000038, 000039, 000041–000052, 000054–000060; a rollback past 000027 (or 000024) refuses, as it must: the
earlier queue daemon would exit on the newer contract.

## Topic report storage

Migrations 000055–000057 install the topic report result family, input storage
functions and reader role on the next deployment. The numbers job stays off;
no deployment setting, scheduler, login or membership is enabled. All three
are additive: existing family rows and functions are unchanged, the new trigger
only recognizes the report input prefix, and earlier code never uses the new
role. Captured comment words remain in PostgreSQL, accessible only through the
restricted functions and existing input-store privileges.

The runner holds its database advisory lock across the release and commits
each file with its checksum receipt. Each file sets `lock_timeout = '200ms'`.
That bounds **each lock acquisition wait**, not total lock holding time. Locks
last until that file commits or rolls back; there is no scan or backfill in the
forward changes. The runner's five-minute statement and transaction ceilings
are the hard upper bounds, not a promise of a 200 ms transaction.

| Migration | Production table locks and participation effect | Manual reversal |
|---|---|---|
| 000055 result family | ROW EXCLUSIVE on `delphi_result_catalog` for one INSERT, until commit. No participation table is touched. | `down/000055_remove_topic_report_family.sql`: SHARE on `delphi_result_families` while checking for stored results, then ROW EXCLUSIVE on the catalog and a lock on the deleted row. Refuses if any result uses the family. |
| 000056 input snapshots | SHARE ROW EXCLUSIVE on `math_job_inputs` for CREATE TRIGGER, until commit: input writers wait, readers continue. Function validation can take ACCESS SHARE on `delphi_jobs` and `math_job_inputs`. No lock on `votes`, `comments`, `participants` or `conversations`. | `down/000056_remove_topic_report_inputs.sql`: SHARE on `delphi_jobs` blocks admission during the reference check; DROP TRIGGER takes ACCESS EXCLUSIVE on `math_job_inputs`. Refuses while a report job refers to an input. Deletes no input or job. |
| 000057 reader role | GRANT changes system catalog ACLs for `conversations`, `comments`, `votes`, `math_main` and `math_bidtopid`. PostgreSQL 17 holds no public table lock at the end of these statements (measured with the transaction open). Ordinary participation reads and writes continue; no participation row lock is taken. CREATE ROLE changes the shared role catalog. | `down/000057_remove_topic_report_reader.sql`: REVOKE changes the same catalog ACLs. Drops only the migration-owned role; unexpected dependencies, including grants in another database, roll back the reversal. |

The reader is NOLOGIN and has only the specified column SELECT grants. Because
roles are cluster-wide, the migration reuses a role marked as created by this
migration in another database, but refuses an unrelated role, elevated role
attributes or inherited role memberships. It does not provision credentials.
All down files take the same migration advisory lock, use the 200 ms lock wait
and five-minute statement/transaction ceilings, and leave runner history alone.
Keep report admission and workers stopped for manual reversal. Run downs in
reverse order with the deployment login; remove each successful reversal's receipt in the same maintenance session before reapply.
A refused down leaves its schema and history intact. Rollback to an older app
needs no down: these changes are additive and the job remains off.

## CI and local test stacks

The migration-runner CI fresh-image step and the local proof use exactly:

```sh
COMPOSE_PROJECT_NAME=polis-migrate-test-my-owned-run \
POLIS_RECOVERY_PG_PORT=55851 \
bash queue-rs/polis-migrate/tests/fresh-image.sh
```

Choose a unique project and unused port on each shared machine. This entrypoint
builds `server/Dockerfile-db`, initializes a fresh database, checks exact receipt
names/checksums/statuses against `release.txt` and the M4/M5/M7 retirement policy,
then restarts and checks that the complete history is unchanged. Both the ready
count and expected receipt set derive from the selection. It removes only its
project volumes/containers and project-specific image tag, including on failure.
It does not replay production rows or prove a production deployment.

After building `docker-compose.test.yml`, run `bash ci/test-migrations.sh`
before starting application services. It waits for Postgres initialization,
then runs `apply` and `check` using the binary and SQL packaged in that image.
It works on fresh and existing test volumes; it never creates history by hand
or bypasses the API startup check. Cypress, server integration and Delphi CI
all use this entrypoint. Server integration also runs the Node startup check
before loading its in-process test app.

Set a unique `COMPOSE_PROJECT_NAME` and `POLIS_RECOVERY_PG_PORT` for a shared
local machine. `POLIS_TEST_ENV_FILE` chooses a test env file (default `test.env`);
optional Compose arguments such as `-f local-ports.yml` support isolated test
stacks. Use the same options when starting and removing your stack.


## Deployment reconciliation records

Use [the reconciliation record](migration-reconciliation.md) for each deployment.
A catalog match is an observation, not proof that a historical file ran. A failed
predicate must lead to a reviewed forward repair or a documented compatible
variant, never to manually inserting a migration row. Unknown historical variants remain review cases; this document does not authorize
a deployment that fails reconciliation. Run the [read-only first-deploy report](migration-upgrade-notes.md)
before the first transition; it does not replace application-health verification.

Historical schema tests that intentionally replay an older inventory use
`polis-migrate prepare-indexes --file PATH` only for header-marked index files.
It shares the deployment parser, advisory lock, budgets, preflight and final
validity checks, but does not write migration history. The harness must commit
earlier DDL and release its transaction before invoking it. The Python helper
`server/bin/apply-test-migration.py` and Node helper
`server/characterization/migrations.cjs` enforce this boundary; both accept
`POLIS_MIGRATE_BIN` or build the locked runner with Cargo. Normal installations,
including database resets, continue to use `apply`/`deploy`.

## Blocs snapshot storage

Migration `000058_store_blocs_inputs.sql` registers `Delphi_Blocs` and installs
scoped admission, input and metadata reads on the existing `math_job_inputs`
store. The input ceiling is 8 MiB for this operation only; the topic report's
512 KiB ceiling is unchanged. Its input prefix is immutable even after job
removal. Admission links the source and stores the atom in one transaction.
The functions belong to `polis_queue_owner`, use the restricted search path,
and grant EXECUTE only to `polis_queue_executor`; PUBLIC has no access. The
metadata function returns at most 4 KiB and never includes votes or embeddings.
The existing NOLOGIN topic-report reader supplies capture columns. No login,
role membership, scheduler, deployment setting or job is enabled.

The forward change is additive. It holds ROW EXCLUSIVE on
`delphi_result_catalog` for one INSERT and SHARE ROW EXCLUSIVE on
`math_job_inputs` for CREATE TRIGGER, until commit. Input writers wait, readers
continue. Function validation may take ACCESS SHARE on `delphi_jobs` and
`math_job_inputs`. There is no scan, backfill, or lock on `votes`, `comments`,
`participants` or `conversations`. Each acquisition has a 200 ms lock timeout;
the runner's five-minute statement and transaction ceilings bound holding time.
These are bounds, not a claim that the transaction lasts 200 ms.

The manual `down/000058_remove_blocs_inputs.sql` takes the runner advisory
lock, SHARE on `delphi_jobs` and `delphi_result_families` during reference checks,
ACCESS EXCLUSIVE on `math_job_inputs` to remove the trigger, and ROW EXCLUSIVE
on the result catalog for the deleted family row, all until commit. Queue
admission/result writes and input access can wait; participation tables remain
untouched. It refuses while a blocs job or result exists and never deletes
retained inputs. Keep admission and workers stopped during reversal. It leaves
the receipt unchanged; remove that receipt only after a successful reversal.
The same lock/statement/transaction bounds apply. Older application releases
may run beside the additive change without running the down.

The capture uses a separate report reader connection and a read-only
repeatable-read transaction: ACCESS SHARE on `conversations`, `comments`,
`votes`, `math_main` and `math_bidtopid`, no row locks, two seconds per statement
and a 30-second connection deadline. Stored-source reads use the queue executor
and immutable artifact/embedding functions, with the same bounds. Readers close
before calculation. Vote values cross the storage boundary through the typed
vote convention module. No participation request, write, or queue dependency
is added. Report and blocs operator commands serialize captures with a shared analysis-only
session advisory lock, released before pure computation. Admission shares the cooperative launch/conversation
locks and snapshot/hour limits; direct SQL is not a substitute for the operator
entry points. Deployment still requires resource/load validation. The stored worker
computes from the immutable capture and preserves bounded refusal categories
and reasons in the durable job. All activation switches remain off by default.

The initial admission path does not enforce a combined attributed-byte retention
quota. A broader campaign needs that accounting, including uniquely retained
source artifacts, before expansion; the atom and codec bounds alone do not
provide a storage retention policy.

## Derived queue functions by operation

Migration `000059_derived_queue_by_operation.sql` adds
`pq_claim_derived_by_operation` and `pq_reap_derived_by_operation`. A worker
can claim or recover derived queue jobs for a specified list of operations.
Both functions belong to `polis_queue_owner`, pin the search path to
`pg_catalog, pg_temp`, and grant EXECUTE to `polis_queue_executor`. The
migration revokes PUBLIC access.

The forward migration installs functions and their grants with a 200 ms lock
wait. It takes no locks on participation tables and updates no jobs. Older
workers can continue to use the existing functions after an application rollback.
For manual reversal, stop workers that call the new functions, then run
`down/000059_remove_derived_queue_by_operation.sql`. It takes the migration
advisory lock and drops only those two functions. It preserves jobs and runner
history. Remove the receipt after a successful reversal before reapplying.

## Report page readers

Migration `000060_add_report_page_readers.sql` creates two NOLOGIN roles for
the dedicated API connections. Both read report identity, moderation fields,
conversation IDs for activity counts, selected result view columns, and stored
artifact wire. The published topic report reader also reads the job timestamp
and report input snapshot. The blocs reader calls the metadata and run record
functions. The capture job keeps its separate reader.

Role creation, comments and grants update PostgreSQL catalogs with a 200 ms
lock wait. Participation reads and writes continue. To reverse, withdraw both
routes and run `down/000060_remove_report_page_readers.sql` as the migrating
login. This revokes the grants and drops the roles in one transaction. Grants
in another database prevent the drop. The runner retains the receipt until
an operator removes it after successful reversal.
