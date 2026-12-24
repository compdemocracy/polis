# polis-math-observer

A separate, read-only program that, for each listed conversation, pairs the
math jobs' committed results of one update with the Python engine's stored
document of the **same** update, judges the pair with the whole-document
verdict (`polis_math_parity::document_verdict::judge`) and prints one line,
`math_shadow_document` version 2, on its own standard output.

The math job daemon is not changed and does not know the observer exists. No
production image builds this package, no package depends on it, and it is off
unless `POLIS_MATH_OBSERVER=1`.

## Running it

```sh
POLIS_MATH_OBSERVER=1 \
POLIS_MATH_OBSERVER_DATABASE_URL=postgresql://<math login>@<host>/<db> \
POLIS_MATH_OBSERVER_TRANSPORT=tls \
POLIS_MATH_OBSERVER_CA_FILE=<ca file> POLIS_MATH_OBSERVER_HOST_ALLOWLIST=<host> \
polis-math-observer --env <queue environment> --math-env <math label> \
  --conversations 12,34 --pace-ms 5000
```

`POLIS_MATH_OBSERVER_TRANSPORT` takes the math jobs' own transport rules
(`tls`, `local`, `loopback`); `POLIS_MATH_OBSERVER_PASSWORD_FILE` is
optional. `--rounds <n>` stops after n passes over the list (0, the default,
runs on). `--pace-ms` is the wait after each sample, with no connection open.

The login is the math jobs' existing one (role `polis_math_worker`). At
start the observer checks that it may read every column it reads (the atoms,
`src/privileges.rs`) and refuses to start, naming the first privilege it
lacks, with exit status 2 and nothing on standard output.

The caller sets its CPU and memory limits (the observer holds one update's
documents, results and votes: up to 8 MiB of document and moderation rows,
8 million matrix cells and 2 million vote rows, a few dense copies of the
matrix at eight bytes a cell; a limit of one CPU and 2 GiB of memory leaves
room for the largest conversation the bounds admit). A process that exceeds
them is stopped by the caller; nothing of the daemon waits on it.

## One sample

One `REPEATABLE READ READ ONLY` transaction with its own lock timeout
(500 ms), statement timeout (5 s), idle timeout (10 s) and a 30 s limit on
the whole read (held when each statement starts and when it ends, before
every fetch of a page of the votes and when it ends, and at the commit: no
vote row is fetched once the limit has passed, and a read that ends past it
is `read_timeout` with `read_deadline`, never judged; a fetch of the votes
asks for at most one row past the bound on rows), on one connection opened for the sample and closed before
anything is computed or printed. Plain `SELECT`s: no write, no advisory lock,
no row lock, no queue claim, no participation pool, no file. The session is
also read-only by default (`default_transaction_read_only=on`).

In that snapshot: the active chains (PCA, k-means under the PCA chain's root,
representativeness under the k-means chain's root), the newest
representativeness result by the daemon's index, and only that result's own
references: its run record, the manifest it names, the k-means result the
manifest names and the PCA result the k-means run folded its votes in, each
by job and output digest, of the update's tick and of the active chain; the
capture the manifest names, and Python's row now. These are only read: one
function (`pair::prove`) takes the three runs' records and the capture's
record and returns a proven pair or a fixed refusal, and only what it
returns is judged. It requires every relation: each record the digest it
is named by; each result, run and manifest of its kind, the conversation,
the label, its active chain and the update's tick; every link between the
three runs both ways; each manifest's previous job of its own chain, of an
earlier tick and never the job itself, and each PCA or k-means run having
read exactly the predecessor or seed its manifest names; every manifest
naming the same capture and every run's votes read up to its T under its
sign, all three the same votes; and the capture now of that tick, digest,
T, conversation and label. Any other pair is `not_compared`
(`digest_mismatch`, `not_the_update` or `python_moved`, with
`math_pca`, `math_kmeans`, `math_repness`, `pca_run_record`,
`kmeans_run_record`, `repness_run_record`, `pca_manifest`,
`kmeans_manifest`, `manifest` or `capture` as the field). Then Python's whole document and the comments' moderation
rows; the votes up to T, whose identity must be the one the
representativeness run recorded.

## The line

Fixed keys, every one on every line, null where there is nothing to say:
`event`, `version` (2), `source` (`sample`), the join key `env`, `job_id`
(the representativeness job) and `math_tick`, `chain_root`, `t`, `column`
(`json`, `jsonb` or `other`), `verdict` (`identical`, `within_bounds`, `differs`,
`not_compared`), `rule` and `field` (the first failing rule of a `differs`;
the field is written only in the verdict's fixed list of the document's own
names, `document_verdict::FIELD_NAMES`, and `*` for every id, position or
other key, so no key or text of either document reaches the line),
`reason` and `reason_field` (of a `not_compared`), `cells_unverified` (true
on every compared line: totals cannot prove both engines read the same vote
cells), the nine `facts`, the per-family `max_abs_error`, `priorities` as
their own result, `failures`, `read_ms`, `compute_ms`. No participant,
comment, vote, coordinate, text or conversation number.

After each pass over the list, `math_shadow_document_counts`: samples, lines,
`duplicate` (a sample of an update already sampled: no line), `missing` (ticks
passed between two samples of a conversation), `unjudged` (every
`not_compared`) and the four verdicts.

## Refusals (never judged)

`no_connection`, `no_active_chain`, `no_result`, `result_removed` (a result
or input the update names is gone, as the removal pass removes them),
`not_the_update`, `digest_mismatch` (the field names which: a run record,
a manifest, a result, or `capture`: Python's row at the same tick changed),
`python_moved` (`ahead`: Python's row has moved past the job's tick),
`python_absent`, `over_bound` (`document`, `cells`, `votes`), `votes_moved`,
`votes_unreadable`, `read_timeout`, `read_failed`, `result_unreadable`,
`python_unreadable`, `rust_document_refused`, `panicked`. Two more,
`moderation_changed` and `inputs`, are found from the inputs before the
Rust's document is built: nothing is built or judged. Every `not_compared`
line carries its `reason` (and `reason_field`), and null for every fact,
every maximum and `failures`.

## Checks

`make check-polis-math-observer` (needs `POLIS_JOBS_TEST_DATABASE_URL`, a
superuser DSN of a throwaway PostgreSQL 17): fmt, clippy, the unit tests, the
database tests (`tests/database.rs`) and the public replay (`tests/replay.rs`).
