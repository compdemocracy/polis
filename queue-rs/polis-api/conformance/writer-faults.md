# Writer fault tests

`writer-faults.py` sends generated votes and comments through real nginx and
the real `polis-api` executable into a disposable, fully migrated PostgreSQL
17 database. The nginx version matches `file-server/nginx.Dockerfile`; its two
writer location templates are included verbatim, including their nine-second
read deadlines and hand-back rules. A small HTTP relay and a PostgreSQL wire
relay inject faults without changing application code or database schema.

These are acceptance tests: a lost write, lost first-contact token, duplicate
participant/write on replay, error reply, or unproved Node fallback makes the
command fail. A 202 is recorded as an unknown outcome, not a confirmed receipt.
Failing cases remain visible in `results.json`; the suite continues through
all cases. Infrastructure failures stop the run with a traceback.

Run from the repository root on a test host with Docker, Python 3, OpenSSL and
the Rust toolchain. Choose unused ports, a fresh artifact directory, and a
unique Compose project and Cargo target directory:

```sh
export COMPOSE_PROJECT_NAME=writer-fault-tests
export CARGO_TARGET_DIR="$HOME/writer-fault-target"
export WRITER_FAULT_ARTIFACTS="$HOME/writer-fault-results"
export WRITER_FAULT_PG_PORT=26410 WRITER_FAULT_NGINX_PORT=26411
export WRITER_FAULT_API_PORT=26412 WRITER_FAULT_DB_PROXY_PORT=26413
export WRITER_FAULT_HTTP_PROXY_PORT=26414 WRITER_FAULT_FALLBACK_PORT=26415
# Docker must resolve this name to the native test host. For Docker Desktop
# use host.docker.internal; the default is host.lima.internal.
export WRITER_FAULT_HOST_GATEWAY=host.lima.internal
ulimit -n 10240
(cd queue-rs && cargo build --locked -p polis-api -p polis-migrate)
python3 queue-rs/polis-api/conformance/writer-faults.py
```

Use `--case votes/first/http_drop` to run one case in a new artifact directory.
The JSON records distinguish the original request from one replay, retaining
any token actually delivered in the first response. Counts are in the order
users, participants, extended participants, vote history, latest votes, comments.
The final replay counts are read after graceful process drain. Each case starts
with fresh process pools, a new conversation, and an independent row oracle.
Comments include an author's agree vote to check atomic storage of both rows.
Votes are submitted only through the product HTTP writer; wire and expected
storage signs come from the vote convention module.

| Fault | Injection point |
| --- | --- |
| `none` | Healthy request control |
| `pg_drop` | Close the database connection when its writer sends COMMIT, before forwarding it |
| `lost_ack` | PostgreSQL has answered COMMIT; close before delivering that acknowledgement |
| `slow_commit` | Hold the actual COMMIT packet for eleven seconds; database transaction deadlines remain in effect |
| `http_drop` | Read a complete successful Rust response, then close its HTTP connection without delivering it |
| `nginx_timeout` | Hold that successful response for eleven seconds, past nginx's unchanged deadline |
| `restart_before_commit` | Kill the actual Rust PID while its COMMIT packet is held, then restart |
| `restart_after_commit` | Kill the actual Rust PID while the committed acknowledgement is held, then restart |
| `db_refused` | Stop the isolated PostgreSQL service, request a write, restart PostgreSQL, then replay |

Every protocol fault must actually reach its boundary; otherwise the result
says `fault_exercised: false` and fails. This matters for routes that hand a
request back before dispatch. The PostgreSQL relay restricts injection to the
three named writer connections, excluding admission and background pools.

The Node destination is a **recorder**, returning synthetic status 599 and
counting requests. It cannot prove successful Node fallback or Node retry
behaviour. It does prove whether nginx sends a potentially committed request
to a second writer. These tests also do not simulate browser storage or retry
policy, disk failure, host failure, or production topology. The slow-COMMIT case
does not disable the real PostgreSQL transaction deadline: an aborted commit
is reported as such through stored row counts, not called a slow successful
commit. The separate HTTP timeout case guarantees a real nginx timeout after
a stored write. No slow report workload runs in this suite; participation pool
isolation remains covered by the existing database tests.

Only this suite's Compose project and child PIDs are stopped. Its generated
keys are deleted even on test failure; logs and JSON remain for review. Remove
the dedicated Cargo target after collecting evidence. Do not use a shared or
production database. No default writer switch or product behaviour changes.

The existing stub-based nginx writer tests can also be run independently:

```sh
NGINX_WRITERS_ONLY=1 X54_NGINX_PREFIX=writer-routing-tests \
  X54_NGINX_PORT=26418 X54_FILES_PORT=26419 \
  bash queue-rs/polis-api/conformance/nginx-routing.sh
```

With `NGINX_WRITERS_ONLY` unset, the original complete routing suite still runs.
