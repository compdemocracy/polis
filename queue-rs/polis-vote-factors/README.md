# Vote factors on the math worker

This local experiment trains a pair of models for comments at the cutoff of a committed math update. One predicts passing. The other predicts agreement among people who decide. A held-out set of later entrants supplies calibration. Only observed cells train the models. Each comment has two rates and two eight-dimensional vectors. The fit discards participant vectors.

The worker runs in its own process. It starts only when `POLIS_JOBS_VOTE_FACTORS=1`. It accepts a dedicated `POLIS_FACTORS_QUEUE_ENV` starting with `factors_`, an explicit list of positive conversation IDs in `POLIS_FACTORS_CONVERSATIONS`, the source label in `POLIS_FACTORS_MATH_ENV` and a loopback-only `POLIS_FACTORS_TEST_DATABASE_URL`. Use a disposable database and a queue namespace used exclusively by this binary. Before the first reaper pass the process refuses a namespace that already contains a math chain of any other kind, including ended chains. This check cannot reserve the namespace against another process starting later. Keep the database isolated for the entire run because the reaper covers all math kinds in that namespace. There is no web subscriber.

Each conversation can have one outstanding job under the current code identity. Admission binds the source update, the excluded comment IDs and a digest of the ordered vote prefix. The execution read checks the prefix again. Two bounded reads trade database load for detection of changes between admission and execution. The source document and the raw votes are excluded from the stored inputs. A matching tick reuses its job. A permanent failure waits for another update. A lower tick or a changed document at the same tick needs operator review and a new source generation.

The source for fitting is the latest typed vote per participant and comment, in the ordered reader's tie order. Moderated and metadata comments are excluded. Each step permits up to one million source rows, 100,000 participants after reduction and 4,096 fitted comments. The math worker stores a binary snapshot of comment factors and small aggregate facts. Its verification function binds the result to the original job. Any later consumer still needs to bind that job to the active source and check age, history and eligibility.

## Storage and disposal

Keep all results for one finite experiment and drop the disposable database afterwards. The binary ignores the shared cleanup setting. The math retention planner expects a different manifest with stored input references and cannot prove which factor inputs are safe to delete. Do not run it on this namespace.

At most one result is stored per admitted tick for each conversation, label, queue namespace and code identity. Each binary snapshot occupies 340 bytes plus 148 per fitted comment (606,548 bytes at the limit). Queue rows, manifests, indexes and other database overhead are additional. Repeated polls at an unchanged tick reuse the same job. New ticks and builds accumulate history without a total size limit. Bound the conversation list and updates for the experiment and discard the database at the end. Long-lived use needs a retention policy that understands the factor manifest.

## Checks

Run `make check-queue-rs` from the repository root for formatting, Clippy in both feature modes, unit tests and database tests. Set `POLIS_JOBS_TEST_DATABASE_URL` to a disposable PostgreSQL 17 database on `127.0.0.1` with an explicit port and trust authentication for test logins. The worker and marks tests create temporary databases and roles and apply the release migrations.

To run just this crate's tests from `queue-rs/`, use these commands. Only the second requires PostgreSQL.

```sh
cargo test --locked -p polis-vote-factors
cargo test --locked -p polis-vote-factors --features jobs-integration --test worker --test marks -- --test-threads=1
```

The two ignored sizing tests measure fitting and calibration on a million generated votes. Run them separately in release mode from `queue-rs/`.

```sh
cargo test --locked --release -p polis-vote-factors --lib -- --ignored --nocapture --test-threads=1
```
