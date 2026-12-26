# The topic comparison probe

The probe compares a finished Python topic run with the Rust comparison
program (`polis-topic-compare`), one run at a time, from what Postgres holds.
It is two programs, run one after the other, and a caller that starts them
as one:

1. **The reader** (this package, `polis-topic-probe-reader`) reads finished
   runs from Postgres through two read-only logins and writes, for each run,
   the request directory the comparison program reads, or one line saying
   why that run is `not_compared`. It starts no other program.
2. **The runner** (`../polis-topic-probe-runner`) takes one request
   directory, starts the comparison program on it in a container with no
   network and hard limits, checks the one line the program prints, and
   writes that line or a fixed `not_compared` reason. It has no database
   client and reads no connection string.
3. **The caller** (`polis-topic-probe-caller`, in the runner's package,
   `../polis-topic-probe-runner/src/bin/caller.rs`) owns the directory the
   two share: it makes `--work`, starts the reader with `--out
   <work>/scratch`, then the runner on each request directory the reader
   wrote, in the reader's order, and removes `--work` whole on every exit
   it can observe, checking that it is gone. Only the reader is given the
   database settings (the caller's environment, less the container
   runtime's variables); each runner is given `HOME`, `PATH` and the
   runtime's variables and nothing else. The caller names no connection
   string itself.

```sh
# The probe as one command: one line per selected run on standard output,
# the runner's for a run with a request directory, else the reader's own
# not_compared line; nothing else.
TOPIC_PROBE_QUEUE_DATABASE_URL=postgresql://<queue login>@<host>/<db> \
TOPIC_PROBE_TEXT_DATABASE_URL=postgresql://<text login>@<host>/<db> \
TOPIC_PROBE_TRANSPORT=<tls|local|loopback> \
polis-topic-probe-caller --reader "$(command -v polis-topic-probe-reader)" \
  --runner "$(command -v polis-topic-probe-runner)" --work <new directory> \
  -- --max-comments 1000 --env <env> --conversation <zid> \
  -- --runtime "$(command -v docker)" --image <image> \
     --program <path of polis-topic-compare in the image> > results.jsonl
```

The caller's exit status: 0 every selected run has its line; 2 its own
misuse, nothing made (`--work` that exists, a parent others may write in,
`--out` or `--request-dir` given, which are the caller's); 3 the reader
ended with another status than 0, printed what the caller cannot read, or
named a request directory outside its scratch (no runner is started); 4 a
runner ended with another status than 0 or did not print one line (no
further runner is started); 5 a hang-up, interrupt or terminate signal,
passed on to the program running at the time; 6 something one of the two
programs should have removed was still there (the caller removed it and
says so on standard error), or `--work` could not be removed.

Each program still runs alone, as before:

```sh
# 1. The reader: one JSON line per run on standard output.
TOPIC_PROBE_QUEUE_DATABASE_URL=postgresql://<queue login>@<host>/<db> \
TOPIC_PROBE_TEXT_DATABASE_URL=postgresql://<text login>@<host>/<db> \
TOPIC_PROBE_TRANSPORT=<tls|local|loopback> \
polis-topic-probe-reader --max-comments 1000 --env <env> --out <new directory> \
  --conversation <zid> > reader.jsonl

# 2. The runner, once for each line whose outcome is "request".
polis-topic-probe-runner --runtime "$(command -v docker)" --image <image> \
  --program <path of polis-topic-compare in the image> \
  --request-dir <out>/<the line's directory> --container-name <name>
```

A run's result is the runner's line when the reader wrote a directory for
it, and the reader's own line (with its reason) when it did not. Both lines
carry the run's `env` and `job_id`; a runner's line also carries the
`run_id` and `attempt_id` the reader wrote into the request, unchanged.

The two programs share one JSON reader that refuses a key named twice and
one definition of the request's name, schema and identity
(`src/shared.rs`, compiled in from the runner's `src/strict.rs` and
`src/request.rs`).

What the probe never does: write to the database, keep a checkpoint or any
record between runs, or change the job daemon (no package of the workspace
depends on either program, and no image builds them).

What it leaves: nothing. The reader's `--out` is the probe's one scratch
directory, owner-only (`0700`), marked (`.polis-topic-probe-scratch`), in a
parent of the same user that nobody else may write in (never `/tmp` itself
or another shared directory). The reader clears it on every exit that hands
no request over: a refusal, every run declined, a failure part way, a
hang-up, interrupt or terminate signal (exit 5). The runner takes only a
request directory inside it, removes that directory after its run whatever
happened, and removes the scratch with the last one. The shared code is
`src/shared.rs` (`scratch` and `interrupt`, compiled in from the runner).

`make check-topic-comparison` runs both programs' tests and the end-to-end
tests (`tests/end_to_end.rs`); see `docs/local-checks.md`.

# polis-topic-probe-reader

The reader of the topic comparison probe. Given a Postgres that holds
finished Python topic runs (a full pipeline run stored by the Postgres
writer), it selects the completed runs of the conversations it is given and
rebuilds, for each, the request directory that the comparison program
`polis-topic-compare` reads, with every input held to a digest the job system
recorded; or it says, for that run, one fixed reason it is not compared.

It is a probe tool. It is meant to run against a detached restore of a
backup, on a machine of its own, inside the network that holds the data. It
writes nothing to the database (both of its transactions are
`REPEATABLE READ READ ONLY`), keeps no record between runs, and starts no
other program: starting the comparison program on a directory is another
tool's work. Nothing in the job daemon or in any image uses it.

## Running it

```sh
TOPIC_PROBE_QUEUE_DATABASE_URL=postgresql://<queue login>@<host>/<db> \
TOPIC_PROBE_TEXT_DATABASE_URL=postgresql://<text login>@<host>/<db> \
TOPIC_PROBE_TRANSPORT=tls TOPIC_PROBE_CA_FILE=<ca.pem> TOPIC_PROBE_HOST_ALLOWLIST=<host> \
polis-topic-probe-reader --max-comments 1000 --env <env> --out <new directory> \
  --conversation <zid> [--conversation <zid> ...] [--embedding-model <name> ...]
```

- `--max-comments` is the switch. Absent, the reader is off: it reads no
  setting, opens no connection, writes nothing and exits 0. Given (1 to
  5,000, the comparison program's own default limit), a run whose embedding
  set holds more comments is `above_max_comments`, before its vectors are
  read.
- Two connection strings, two logins: the queue login (the existing role
  `polis_queue_executor`) reads the runs; the text login (the existing role
  `polis_topic_report_reader`) reads comment texts. They must differ. The
  transport rules are the job daemon's: `tls` (verify-full against
  `TOPIC_PROBE_CA_FILE`, hosts in `TOPIC_PROBE_HOST_ALLOWLIST`), `local`
  (Unix socket) or `loopback`. Passwords may come from
  `TOPIC_PROBE_QUEUE_PASSWORD_FILE` and `TOPIC_PROBE_TEXT_PASSWORD_FILE`.
- `--embedding-model` names the models a run's embedding set is looked for
  under; by default the two the release seeds (migrations 000038 and 000046).
- `--out` must not exist, and its parent must be a directory of the same
  user that nobody else may write in. It is made owner-only with its mark;
  each request directory is `<out>/<job id>/`, written whole or not at all,
  readable by the container's user and by nobody else on the host, who
  cannot enter `<out>`. It is kept only when at least one run is a request
  (for the runner, which removes each request directory and `<out>` with
  the last); otherwise it is removed before the reader exits.

On standard output, one JSON line per selected run
(`polis-topic-probe-reader.run/2`: the job, its conversation, `outcome`
`request` with its attempt, how many of its texts are bound and how many
are withheld, and whether its clustering fell back, or `not_compared` with
its `reason`), then one summary line
(`polis-topic-probe-reader.summary/1`). No text, vector or log line is
printed.

Exit status: 0 done (whatever each run's outcome), 2 a usage error (an
`--out` that exists or whose parent others may write in among them), 3
refused before anything is read (a connection setting, or the login check),
4 a failure of the database or of a write part way, 5 a hang-up, interrupt
or terminate signal. On every status but 0 with a request, `--out` is
removed.

## The login check

Inside its two transactions, before anything is read, the reader asks
Postgres about each login (`src/access.rs`): the queue login must hold SELECT
on `delphi_result_jobs` and EXECUTE on `pd_run_record`, `pq_attempt_logs`,
`pd_result_artifact_wire`, `pd_embedding_set` and `pd_embedding_rows`; the
text login SELECT on `comments.zid`, `comments.tid` and `comments.txt`;
neither may hold INSERT, UPDATE, DELETE, TRUNCATE or TRIGGER on the relation
it reads, INSERT or UPDATE on a column of it, own it or any of the five
functions, or be a superuser. A refusal names the login and the privilege.

## What a request directory holds, and where each part comes from

| File | Read from | Held to |
|---|---|---|
| `topic-compare-request.json` | made here, as the job daemon makes it (`polis-jobs.topic-compare-request/2`) | the digests below |
| `<family>.jsonl`, five families | `pd_result_artifact_wire` of the run's own result artifact | the SHA-256 the run record lists for the family in this attempt's batch, and the batch's seal (computed again from the run record's families) |
| `embeddings.spool` | the attempt's own embedding set (`pd_embedding_set`), its rows by binary COPY of `pd_embedding_rows`, written in the job daemon's spool layout | the set's digest, and Python's receipt (below) |
| `output-manifest.json` | the attempt's stored output (`pq_attempt_logs`): the manifest line whose SHA-256 is the job's output manifest digest | that digest |
| `inputs/comments.json` | `comments.txt` by conversation and comment id, for each comment in the spool, with the text login (`tid`, `txt`, `zid`) | the SHA-256 stored beside its vector: a text that is not the run's own bytes (edited since) is withheld (`texts_withheld`), so the program finds it missing and says `text_missing` for the stages that need the texts; the program holds each written text to the same digest |

The counts in the request are the run's own step lines' (`delphi_step/1` on
the attempt's standard output): Python's count of the comments it laid out
is the `umap` step's `n_comments`, EVoC's tree count the `evoc` step's
`n_trees` (source `evoc_step`), each with the word for why it is missing
(`absent`, `null`, `unrecorded`, `unreadable`, `unread`). Every `umap` and
`evoc` line must name the job and the attempt.

A run whose `evoc` step line says `fallback: true` (EVoC failed and Python
clustered with KMeans) has its tree count withheld with the word `null` (its
layers did not come from a forest), so the program says `not_compared`
(`tree_count_null`) for the layers and compares the map as before; the
request also carries `python_fell_back: true`, which the program reports,
and the run's line says `python_fell_back`. A run that did not fall back is
written as before, without the key. A run whose `ok` `evoc` lines disagree,
one of them saying `fallback: true` (both values in one attempt, or a claim
beside a line that records none), is not known to have fallen back or not:
its tree count is withheld with the word `unreadable` (the program says
`not_compared`, `tree_count_unreadable`, for the layers), the request
carries no `python_fell_back`, and the run's line says
`python_fell_back: null`. The run's line says `null` too when the lines do
not record it.

Python's receipt: when Python writes its output manifest it prints, on
standard error, the manifest's length and SHA-256. That manifest is the
sealed one without its `results` and with its two spool descriptors (every
family of the batch, empty ones included, and the embeddings spool). The
reader writes it again from what it rebuilt, as Python writes it (sorted
keys, no white space, UTF-8, one newline), and its length and SHA-256 must
be the receipt's. This is what proves the rebuilt vectors are the ones
Python laid out: a stored embedding row keeps the vector of the run that
stored it first, so a set's digest can be right while its vectors are not
this run's.

## Why a run is not compared

One word per run: `run_record_missing`, `run_record_unreadable`,
`other_conversation`, `run_unfinished`, `not_full_pipeline`, `named_run`,
`rule_unknown`, `not_postgres_writer`, `scope_mismatch`,
`attempt_unsuccessful`, `manifest_missing`, `manifest_unreadable`,
`manifest_mismatch`, `family_missing`, `family_not_own`,
`family_unreadable`, `seal_mismatch`, `log_gap`, `log_truncated`,
`log_over_bound`, `step_identity`, `duplicate_key` (any object, at any depth,
of anything the reader parses that names one key twice), `receipt_missing`,
`receipt_ambiguous`, `embedding_set_missing`, `embedding_set_not_own`,
`embedding_set_ambiguous`, `embedding_set_unreadable`, `above_max_comments`,
`embedding_digest_mismatch`, `manifest_unprovable` (a manifest holding a
number with a fraction, which cannot be written again as Python wrote it),
`receipt_mismatch`.

## Checks

`make check-topic-probe-reader` (needs `POLIS_JOBS_TEST_DATABASE_URL`, a
throwaway PostgreSQL 17 on a loopback address, and `python3`): formatting,
Clippy, the unit tests, the database tests (`tests/from_rows.rs`: runs stored
through the release's functions and the job daemon's own staging, then read
back; `tests/scratch.rs`: the scratch after each exit path), and that no
package depends on the reader and no Dockerfile names it.
