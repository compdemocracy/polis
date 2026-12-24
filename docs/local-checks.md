# Local verification commands

Run these commands from a disposable checkout. Workflows delegate their work to
the same scripts, keeping runtime setup, event conditions, service provisioning,
artifact transfer and publication in Actions. Missing prerequisites fail the
check. No command reduces the test selection or changes an assertion.

| Job | Entry point | Runtime / services |
| --- | --- | --- |
| Participation alpha | `make check-client-alpha` | Node 24.22.1 |
| Admin | `make check-client-admin` | Node 24.22.1 |
| Report | `make check-client-report` | Node 24.22.1 |
| Topic map package | `make check-client-topic-map` | Node 24.22.1 |
| Topic map page | `make check-client-topic-map-embed` | Node 24.22.1 |
| Topic report page | `make check-client-topic-report` | Node 24.22.1 |
| ESLint | `make check-lint` | Node 24.22.1 |
| Provenance | `make check-job-provenance` | Node 22.23.4 |
| Job views | `make check-job-views` | Node 22.23.4, UTC |
| Vote-sign lint | `make check-vote-sign-lint` | Python 3, Git index |
| Two storage conventions | `make check-vote-conventions` | Node 22.23.4, Python 3.12, Docker |
| Coordinator | `make check-coordinator` | Node 24.22.1, Python 3.12, pinned Rust, Docker, full Git history |
| Queue, comment scores and vote factors | `make check-queue-rs` | pinned Rust, Python 3, PostgreSQL 17 |
| Authority | `bash scripts/test-polis-auth.sh` | pinned Rust, PostgreSQL 17 |
| API | `make check-polis-api` | pinned Rust, Python 3, PostgreSQL 17, Docker |
| Migration runner | `make check-polis-migrate` | Node 22.23.4, pinned Rust, Docker |
| Topic map generator | `make check-polis-topic-map` | pinned Rust |
| Topic namer | `make check-polis-topic-names` | pinned Rust |
| Routing equation crate | `make check-polis-routing-equation` | pinned Rust, Python 3, the base branch fetched |
| Learning draw crate | `make check-polis-learning-draw` | pinned Rust, Python 3 |
| Topic comparison probe reader | `make check-topic-probe-reader` | pinned Rust, Python 3, PostgreSQL 17 |
| Topic comparison probe, reader and runner | `make check-topic-comparison` | pinned Rust, Python 3, PostgreSQL 17, Docker |
| Vote matrix, PCA and k-means crate | `make check-polis-pca-kmeans` | pinned Rust, Python 3 |
| Math outputs crate | `make check-polis-math-outputs` | pinned Rust, Python 3 |
| Math parity crate | `make check-polis-math-parity` | pinned Rust, Python 3 |
| The Delphi and API images' Rust builds from what those images copy, with their ignore files pinned (not the migration image) | `make check-production-compile-set` | pinned Rust |
| Job graphs | `make check-job-graphs` | Node 22.23.4, pinned Rust, Python 3, Docker |
| CLI | `make check-polis-cli` | Python 3.12, pinned Rust |
| CLI differential | `make check-polis-cli-differential` | pinned Rust, Python 3, Docker |
| Mixed identity | `make check-mixed-identity` | Node 24.22.1, pinned Rust, Docker |
| Identity recordings | `make check-identity-recordings` | Docker, pinned Rust, Python 3 |
| Treevite recordings | `make check-treevite-recordings` | Docker, Python 3 |
| Comment recordings | `make check-post-comments-recordings` | Docker, Python 3 |
| Collective statements | `make check-collective-statement-recordings` | Node 22.23.4, Python 3.12, PostgreSQL 17.11, DynamoDB Local |
| Delphi characterization | `make check-delphi-characterization` | Node 22.23.4, Python 3.12, PostgreSQL 17.11, DynamoDB Local |
| Nginx production upstreams | `make check-nginx-upstreams` | Python 3.12, gettext envsubst |
| Routing recordings | `make check-routing-recordings` | Node 22.23.4, PostgreSQL 17.11 |
| Route census | `make check-route-census` | Node 22.23.4, Docker; owned Compose project, three distinct ports below 32768 and server/PostgreSQL/OIDC image tags |
| Server integration | `make check-server-integration` | Node 22.23.4, Python 3, mkcert, Docker |
| Delphi result reads | `make check-delphi-result-reads` | Node 24.22.1, pinned Rust, Docker |
| Delphi writers | `make check-dynamo-writers` | pinned Rust, Docker |
| Importer | `make check-production-import` | Docker, Python 3 |
| Dynamo removal | `make check-dynamo-removal` | Node 22.23.4, Python 3.12, pinned Rust, Docker |
| Embeddings table | `make check-embeddings-table` | Python 3.12, pinned Rust, Docker |
| TLS trust | `make check-tls-trust` | Python 3, Docker; Node 22.23.4 for server selection |
| Test images | `bash ci/local/test-images.sh build --tag TAG` | Docker Buildx |
| E2E shard | `bash ci/local/e2e.sh --shard I/6` | Docker, Node/npm, Python 3, mkcert |
| E2E combine | `bash ci/local/e2e.sh combine DIR...` | Python 3; all six shard receipts |
| Delphi Python tests: images, six shards, combine | `make check-delphi-python-tests` | Docker Buildx, Python 3 |
| Delphi shadow CPU priority (load test; no hosted job) | `make check-delphi-shadow-cpu-priority` | Docker Buildx, Python 3; a quiet host with at least 4 CPUs |
| Delphi shadow job graph recovery (Docker proofs; no hosted job) | `make check-shadow-graph-recovery` | Docker Buildx, pinned Rust, Python 3; an owned project and `POLIS_RECOVERY_PG_PORT` |

The unchanged golden guards remain separate jobs: invoke
`sh ci/vote_path_golden_guard.sh BASE` and
`sh ci/collective_statement_golden_guard.sh BASE`. Comment, routing and job-view
PR guards run inside their entrypoints when `GITHUB_EVENT_NAME=pull_request`.
Set `CHECK_BASE_REF` to the actual comparison ref for the comment guard. A push
run and a pull-request run are different inputs; do not claim one for the other.

Use the exact service image/digest and configuration in the corresponding
workflow. GitHub service containers are prerequisites, not created implicitly
by the extracted shell scripts. Supply `POLIS_JOBS_TEST_DATABASE_URL`,
`POLIS_AUTH_TEST_DATABASE_URL`, and `POLIS_API_TEST_DATABASE_URL` to the jobs
that use them. Authority and queue databases are separate. The collective and
Delphi characterization safety checks require their fixed localhost ports and
fixture stores; use an exclusive environment for these jobs. Set
`CHECK_DYNAMODB_NAME` to an owned container name. An isolated container runner
can set `CHECK_DYNAMODB_NETWORK=container:OWNED_POSTGRES_CONTAINER` to put
DynamoDB beside its PostgreSQL fixture; the fixed safety ports then remain
inside that owned namespace and any published PostgreSQL port can be unique.

For Compose jobs choose an unused `COMPOSE_PROJECT_NAME`,
`POLIS_RECOVERY_PG_PORT` and matching `RECOVERY_PG_PORT`. Preserve each existing
script's required name prefix. Before starting, verify every image name, port,
container and output directory belongs to this run. Never reuse another run's
project. The entrypoints refuse occupied Compose projects before registering
cleanup. Existing scripts retain their own safety checks.

The route-census target regenerates `server/characterization/inventory.json`
with the existing extractor and prints a route summary, regeneration command and
unified diff on any byte difference.
It retains the recorded extraction commit while checking the source hash and
all route fields. It then starts the characterization server and runs
`cli.cjs coverage` against its mounted routes. Set `COMPOSE_PROJECT_NAME`,
`POLIS_RECOVERY_PG_PORT`, `P027_HTTP_PORT`, `P027_CONTROL_PORT`,
`P027_SERVER_IMAGE`, `P027_POSTGRES_IMAGE` and `P027_OIDC_IMAGE` as in
`route-census.yml`, using owned names and distinct ports below 32768 on every
platform. Readiness and database connections stay on the internal Docker network;
any host-side database probes must use `127.0.0.1`. The target removes its Compose
services and volumes on exit.

Any edit to `server/app.ts`, even a comment, changes the census source hash or
registration lines: after installing dependencies in `server/`, regenerate from
the repository root with the command below and commit `inventory.json` in the
same change.

```sh
out="$(mktemp -d)/census" && node server/characterization/route-inventory.cjs . server/characterization/inventory.json "$out" "$(git rev-parse HEAD)" && cp "$out/inventory.json" server/characterization/inventory.json
```

Recording jobs use `P027_SERVER_IMAGE`, `P027_POSTGRES_IMAGE`,
`P027_OIDC_IMAGE`, `P027_FILE_SERVER_IMAGE`, `P027_SOURCE_COMMIT`,
`P027_PORT_MIN`, `P027_PORT_MAX`, `P027_HTTP_PORT` and `P027_CONTROL_PORT` as
shown by their workflows. Set the image variables to owned tags. The API job
also accepts `POLIS_API_TEST_IMAGE`, `POLIS_VERSION_SERVER_IMAGE`,
`IMPORTANCE_PROJECT`, `IMPORTANCE_PG_PORT`, `IMPORTANCE_API_PORT`,
`IMPORTANCE_OFF_PORT`, and `X54_NGINX_PREFIX`. Its defaults retain the hosted
names; on a shared Docker host supply unique values. Before any tests or builds,
the API job derives `GITHUB_SHA` from the full checked-out commit using Git
when it is unset or empty; an explicitly supplied hosted SHA is preserved.
Local runs therefore need a real Git checkout or an explicit `GITHUB_SHA`.

`make check-polis-learning-draw` checks formatting, runs Clippy and the tests
(including the allocation test), and verifies that the only direct dependency
is the locked `sha2` package from crates.io.

`make check-topic-probe-reader` checks formatting, runs Clippy with and
without `db-tests`, runs the unit tests and the database tests (on the
throwaway PostgreSQL 17 named by `POLIS_JOBS_TEST_DATABASE_URL`, with
`python3` or `POLIS_JOBS_TEST_PYTHON`), and verifies that no package of the
workspace depends on the reader and that no Dockerfile names it.

`make check-topic-comparison` runs `make check-topic-probe-reader`, then the
runner's formatting, Clippy and tests and the same two production rules for
it, then the runner's container tests and the end-to-end tests (a run stored
in the database, the reader's request directory for it, the runner starting
a stand-in program on that directory, and the same through the probe's
caller, `polis-topic-probe-caller`, which starts both and leaves nothing)
with the container runtime named by
`POLIS_TOPIC_PROBE_RUNTIME`. The stand-ins' image is made from a base image
already on the host (`POLIS_TOPIC_PROBE_BASE_IMAGE`, default
`python:3.11-slim`); nothing is pulled. The image, the scratch under
`.ci-out/` and every container are named for the run and removed at the end.

`make check-queue-rs` checks formatting for `polis-vote-factors`, runs Clippy
with and without `jobs-integration`, and runs the unit tests. The worker and
marks tests run serially on the queue's disposable PostgreSQL 17 cluster.
Set `POLIS_JOBS_TEST_DATABASE_URL` to the test database on `127.0.0.1` with
an explicit port and trust authentication for test logins. The tests create
databases and roles. The two [release sizing tests](../queue-rs/polis-vote-factors/README.md#checks)
are opt-in.

`make check-queue-rs` also runs the scores job and the API loader against the same
publication. The job test keeps its disposable database alive until the API
test finishes. To run just that check with `POLIS_JOBS_TEST_DATABASE_URL` set,
run this command from `queue-rs/`.

```sh
cargo test --locked -p polis-math-routing --features jobs-integration --test run -- --ignored --exact paired::published_pair_reaches_the_api_loader --nocapture
```

The API entry point pins `RUST_TEST_THREADS=2` for its full Rust test suite,
overriding any inherited value for that step. Local and hosted runs both use
`make check-polis-api`. Each database test can open several pools: on a 14-core
host, sampling `pg_stat_activity` every 100 ms measured peaks of 70 client
connections at default parallelism and 14 to 30 at two threads across repeats,
including one sampler connection, against PostgreSQL's default limit of 100.
These are sampled peaks, not upper bounds. At a shell open-file limit of 256,
default parallelism also fails tests with "Too many open files"; two threads pass. Two threads leave headroom without requiring a larger test
database; test selection, assertions and concurrency within each test are unchanged.

The API entry point runs its full Rust database test suite twice. The first
pass uses test databases as PostgreSQL creates them, so every table a test
builds has the shape the migrations give it. The second pass runs the same
tests, unchanged, on the shape of an installation whose database predates the
migrations: such a database stores the math documents as `json` where the
migrations build `jsonb`, keeps some columns in another order, has a few
columns the migrations never create and lacks two they do. A statement can
depend on any of that without saying so (a function that exists for `jsonb`
only, a `SELECT *` read by position), and only a database in that shape shows
it. `queue-rs/polis-api/tests/older_database_shape.sql` records the shape of
the thirteen tables that differ and that the API reads, and reshapes a table
with one of those names when it is created; its header says exactly what is
and is not reproduced. Between the passes the entry point installs it in the
test database and in that server's `template1` (every database a test creates
is a copy of `template1`), sets `POLIS_API_TEST_DATABASE_SHAPE=older` for the
second pass, and removes it afterwards, also when the tests fail. Installing
needs a superuser, and `template1` is shared by the whole server, so
`POLIS_API_TEST_DATABASE_URL` must name a server that belongs to this run. One
test in each pass checks that its databases have the shape the pass names, so
a shape left installed by an interrupted run fails the first pass instead of
changing it silently; the first pass also begins by removing it. To run one
pass by hand:

```sh
cd queue-rs
cargo run --locked -p polis-api --example older_database_shape -- install
POLIS_API_TEST_DATABASE_SHAPE=older RUST_TEST_THREADS=2 \
  cargo test --locked -p polis-api --features db-tests
cargo run --locked -p polis-api --example older_database_shape -- remove
```

A test that needs a table in one particular column order, in both passes,
creates it under another name and renames it; a test that loads a table by
position declares fewer columns than the migrations' table or names the
columns it inserts. The release-mode queue test runs in the first pass only.

On a dedicated Linux timing host, run the additional vote writer test with
`POLIS_API_TEST_DATABASE_URL` set to an isolated PostgreSQL 17 server. The
command below requires cgroup v2 and a systemd user manager with CPU and
memory control. Cargo builds outside the limits. The test checks the limits,
runs the same votes twice and applies the release test's criteria to each
run. The first run has no loader. In the second run the writer uses a paired
loader that refreshes while votes arrive.

```sh
cd queue-rs
cargo test --release --locked -j 4 -p polis-api --bin polis-api --features db-tests \
  --config 'target."cfg(unix)".runner = ["systemd-run", "--user", "--scope", "-p", "CPUQuota=25%", "-p", "MemoryMax=256M"]' \
  -- --ignored --exact post_votes::tests::safety::priority_capacity::sustained_votes_keep_delivering_with_a_refreshing_paired_loader --nocapture
```

A migration that adds a column to one of the thirteen tables also adds it to
`older_database_shape.sql`, as the last row of that table and marked `later`
(the file's header says why). Until it does,
`every_migration_applies_and_the_listed_tables_take_the_older_shape` fails in
both passes and says so. Most tables the tests declare have fewer columns than
the migrations' tables: in the second pass those keep the order the test gave
them, and only their `jsonb` math documents become `json`.

CLI differential needs
its `CLI_DIFF_*_IMAGE` variables and an independent `SETUP_ADMISSION_PROJECT`.
Mixed identity uses all six `MIXED_*_PORT` / `POLIS_MIXED_WORKER_PORT` values.
Result reads uses `RESULT_READS_PROJECT`, `RESULT_READS_PG_PORT` and
`RESULT_READS_DYNAMO_PORT`. Delphi writers needs a `polis-graph-test-` project
and the importer a `polis-import-test-` project, each with
`POLIS_RECOVERY_PG_PORT`. Their proof logs go to `.ci-out/<project>`, which
must not exist yet: a rerun needs a new project or that directory removed.
Result reads and Delphi writers refuse to start while a container (or, for
the writers, the cargo volume) that their launchers create and remove already
exists. The writers target removes the cargo volume it created and fails if
Docker cannot confirm the volume is gone. These checks belong to the make
targets: the launcher scripts called directly, as the hosted workflows call
them, still remove those container names whoever created them. Refer to the
existing script's usage for each.

Set `OUT` and `VOTE_GATE_PG_PORT` for the two-convention gate. Its advisory v1
comparison may fail, just as the hosted step has `continue-on-error`; the v0
check and v1 ratchet remain required. TLS is a twelve-image matrix: set one
`TLS_IMAGE_SELECTION` from the workflow and an owned `TLS_IMAGE_TAG`, and run
every leg. The server leg also runs the backup-package tests.

Server integration needs an owned `RUNNER_TEMP`, `POLIS_TEST_IMAGE_TAG`,
Compose project and database port. When `RUNNER_ENVIRONMENT=github-hosted`,
the shared entry point installs mkcert from the signed Ubuntu package
repositories with three download retries and trusts its CA. A failed package
index update or install stops setup with an error naming the failed step.
There is no GitHub release download. Local and self-hosted runs use the
existing mkcert and leave host trust stores unchanged.
It generates certificates and edits only
the disposable checkout's test environment. Other service ports follow the
existing test stack. Choose published ports below 32768 (for example 20000–29999);
the entrypoint refuses any published Compose port at or above 32768 before
setup. macOS can allocate an IPv6 ephemeral socket on a port already held by
an IPv4 container forwarder, sending database connections to a test listener
or back to themselves. The test database URLs use `127.0.0.1` to reach the
IPv4 forwarder directly; use that host for an explicit migration `DATABASE_URL`
override too. It retains the original 60-iteration readiness loop,
contract generation check, migration check and Jest arguments. A redundant,
nonfatal AWS CLI localhost diagnostic is omitted; Dynamo readiness still uses
the same HTTP request. No cloud account is needed.

For E2E, the shared entry point installs mkcert from the signed Ubuntu package
repositories when `RUNNER_ENVIRONMENT=github-hosted`, with three
package-download retries, and trusts its CA there. Package failures stop setup
with an error naming the failed apt step. It does not download a GitHub release.
The distribution's mkcert 1.4.4 supports the DNS names and IP addresses used by
the test certificates. Local and self-hosted runs use the existing mkcert and
leave host trust stores unchanged.

For E2E use an exclusive host with the fixed stack ports free. Set
`E2E_CHECK_PROJECT` and `E2E_CHECK_OUT` per shard, and leave `E2E_CHECK_KEEP`
unset so each owned stack is removed. Build or load the exact pinned images
first and set `POLIS_TEST_IMAGES` to the owned image tag. Combine only
complete six-shard receipts; a missing shard is a failed check.

The Delphi target runs the workflow's eight jobs in order. It builds the
postgres and delphi images as `polis-test-*:$COMPOSE_PROJECT_NAME`, runs every
shard from them as project `$COMPOSE_PROJECT_NAME-shard-I`, and combines only
when all six shard processes exited 0. Results go to
`.ci-out/$COMPOSE_PROJECT_NAME`. Set `DELPHI_PYTHON_LEG` (`images`, `shard-1`
to `shard-6`, `combine`) to run one job. A job run on its own also needs
`DELPHI_PYTHON_RUN`, a run name chosen new for every run; the jobs of one run
share it and `COMPOSE_PROJECT_NAME`. The full run makes and prints one when it
is unset. The `images` job starts the run: it first removes every receipt of
the previous one, and records the run, the source identity and the image ids
only after its build succeeds. A shard job first removes its own receipt and
runs only against its run's images and an unchanged source, so it can be
retried within the run; any source change needs a new run. The combine
accepts only six shard receipts of the run it is asked for, with one source
and one image build, so receipts that a new run could not remove are refused.
If the source identity or the image ids cannot be read, the job fails. Leave
`DELPHI_CHECK_KEEP` unset.

The Delphi shadow CPU priority target runs `delphi/tests/shadow/cpu_priority.sh`
against this checkout's `docker-compose.yml`: the `math-python` and
`delphi-shadow` services as the file defines them (CPU weight, CPU cap, memory
ceiling, OOM adjustment, thread settings), with only their image, network and
command changed. In both modes the math engine's cold recompute of the public
biodiversity conversation, with the shadow's embedding step running flat out,
must take at most `1 + SHADOW_CPU_TOLERANCE` (0.15) times its time with the
shadow frozen, and the measured slowdown is printed whatever the verdict; the
shadow's cgroup must report CPU weight 1. The bound is a chosen operating
limit, the same in both modes: the shadow may slow a recompute by about 10 %
while it embeds, with room for measurement noise. Measured with the image's
embedding model: on a 12-vCPU arm64 host about 1.05-1.07 behind a 2-CPU limit
and 1.09-1.13 with none; on a 6-core, 12-thread x86 desktop with
hyperthreading 1.16-1.17 behind a 2-CPU limit and 1.41-1.43 with none, so
there the check fails in both modes. The 2-CPU limit is the default because
without one, on hyperthreaded x86, the math engine paid about 2.5 times the
slowdown for 1.7 times the shadow's speed. By default (a 2-CPU limit) every
thread library in the shadow must run one thread per CPU of the limit, its
embedding throughput must be within `SHADOW_CPU_BAND` (0.10) of the same work
in a plain container on the same CPUs with one thread per CPU (measured 0.98
to 1.00 of it), and the old configuration, the libraries counting every CPU
of the host inside that limit, must fall outside the band (measured 0.22 to
0.55 of it), so a lost thread rule fails. With
`SHADOW_CPU_SETTINGS=DELPHI_SHADOW_CONTAINER_CPUS=0` (no limit) no thread
count may be set and the throughput must reach `SHADOW_CPU_MIN_SCALE` (1.5)
times two threads on two CPUs. Set an owned
`COMPOSE_PROJECT_NAME`; it builds the Delphi image unless `SHADOW_CPU_IMAGE`
names one, publishes no port and needs no network. Its verdict depends on
timing, so it is a work-box check with no hosted job: run it on a quiet host,
nothing else busy, with at least 4 CPUs (8 or more to see scaling). Results,
with every timing they were computed from, go to `.ci-out/<project>`.

The Delphi shadow job graph recovery target runs the two Docker proofs of the
graph executor and the scheduler, `delphi/tests/shadow/graph_recovery.py` (the
executor killed mid-node, then its container replaced, the same container
restarted, or its journal lost; a second daemon on one journal refused; no exit
proof invented for a lost journal) and
`delphi/tests/shadow/graph_scheduler_limits.py` (the scheduler stopped with a
graph in flight and restarted with the graph list cleared, under its deployed
256 MiB and quarter-CPU limits). Each runs against its own database on one
owned PostgreSQL 17 container (`<project>-graph-recovery-pg`, published on
`POLIS_RECOVERY_PG_PORT`), with every migration applied and checked by
`polis-migrate`. It builds the Delphi test image unless
`SHADOW_GRAPH_RECOVERY_IMAGE` names one (for example the image the Delphi
target built), and removes the container and the image it built. Results go to
a new `run-<time>` directory inside `.ci-out/<project>`, so it may be run again
with the same project. No hosted job runs it yet.

`python3 ci/tests/test_local_entry_points.py` tests these entry points'
refusals, receipts and cleanup with stub executables; it needs no Docker. No
hosted job runs it yet.

These targets keep their own results under `.ci-out`, but some of what the
suites they run write is not confined there:
- crate targets (`queue-rs/target`, `polis-cli/target`) and
  `server/node_modules`, because the launchers run
  `queue-rs/target/debug/polis-migrate` and install with `npm ci`; result
  reads skips `npm ci` when `server/node_modules` already exists;
- the importer's launcher-mount test (`scripts/test-import-launcher-mounts.py`),
  which makes its own temporary directory and UUID-named Docker resources
  outside the caller's project, and removes them when it ends;
- host caches, which follow `CARGO_HOME`, `npm_config_cache` and
  `UV_CACHE_DIR`.
Run them from a disposable checkout with owned cache locations.

The coordinator workflow deliberately keeps its literal inline work steps:
its existing required-job control asserts those commands. The matching local
target additionally requires `COORDINATOR_TLS_PROJECT` (a unique
`coordinator-tls-` name), `COORDINATOR_TLS_PORT`, and a new `COORDINATOR_OUT`
outside the checkout. Both ports must differ and pass `ci/host_ports.py`. Use a
clean full-history source. `CHECK_SOURCE_ROOT` can select that pristine source
when reviewing an uncommitted launcher; it changes the execution directory,
not the campaign's source checks or admission rules. The recorded platform and
compressor pins still apply. Do not substitute a different runtime or weaken
admission to claim parity.

Use a private Python environment and checkout-local Cargo targets. Unset an
inherited `CARGO_TARGET_DIR` when a harness locates binaries in its crate's
`target` directory. On Docker Desktop or Colima, put `TMPDIR` in an owned,
shared directory so TLS certificate mounts resolve. Retain exit codes, counts,
runtime versions and wall times before deleting owned stacks, volumes,
node_modules, targets and images. Release and deployment workflows are not
local verification commands.

The API entrypoint defaults `IMPORTANCE_API_IMAGE` to `POLIS_API_TEST_IMAGE`, so the final statement-importance proof uses the same image built by the job. Set either override only to images owned by this run.

### Shared host-port range

All local check and replay launchers use `ci/host_ports.py`: an explicit host
publication must be in 1..32767. Choose unused unprivileged ports, normally
20000..29999, and a unique Compose project. Fixed web ports such as 80 and 443
remain in range. Zero, dynamic publications and ranges crossing the upper
bound are refused. Use `127.0.0.1` for a host-side PostgreSQL URL; container
service names remain unchanged.

The upper bound stays below both Linux's default ephemeral range
(32768..60999) and macOS's (49152..65535). In particular, an IPv6 ephemeral
socket must not take a port used by an IPv4 container forwarder. On a host
with a customized ephemeral range, reserve the selected ports outside it
before running these checks. Port preflight does not reserve a socket against
another concurrent harness: each invocation still needs its own ports.

Characterization keeps its three distinct ports and optional narrower
`P027_PORT_MIN`/`P027_PORT_MAX` window; its default window is 25930..25939.
The CLI differential imports that same validator. Recorded HTTP assertions,
load levels and deadlines do not depend on the host-side port numbers.

Host-port validation reads only the inputs named by each launcher. Unrelated
shell variables do not affect a check. Direct database harnesses refuse port
5432 to avoid connecting to the development database; fixed Compose
publications may still use it. Run `make check-host-ports` with Python 3.12 and
psycopg2 installed to test the shared rule and its isolation checks. The same
check scans every workflow's literal environment and service-port inputs, local
and conformance shell launchers, shell helpers and test Compose defaults.
It lists tracked and nonignored untracked files through Git; ignored output
directories are excluded and symbolic links are refused. It also runs the
coordinator tunnel-window boundary tests.
Failures name the file, line and variable. Computed values still pass through
the launcher's runtime validator; container listeners are not host inputs.
`make test-recovery` and `make test-recovery-races` default to 25432 and validate
`RECOVERY_PG_PORT` before starting Docker. Both Compose and the pytest URL use
that value. Set a unique `COMPOSE_PROJECT_NAME` and choose a free
`RECOVERY_PG_PORT` for concurrent recovery runs. Concurrent
API checks must set distinct `X54_NGINX_PORT` and `X54_FILES_PORT` values.

`make check-polis-api` starts with the offline vendored-postgres provenance/delta
check and its tests (Python 3.11+); see `queue-rs/vendor/postgres/README.md` for
the checksum-verified refresh procedure. No registry cache or network is needed.
