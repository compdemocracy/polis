# CLI differential loop

Run the real CLI against one generated database with Node routing, reset the
fixture and local credential/files state, then run it again with every inventoried
staged Rust route enabled. This is independent of the byte replays: it neither starts
those runners nor reads a recording archive. Byte replays remain the wire gate.

Build the CLI and five local images from the source being tested:

```sh
(cd polis-cli && cargo build --locked -p polis --features fixture-ids)
docker build --target prod --build-arg NODE_ENV=production -t cli-diff-node -f server/Dockerfile .
docker build --build-context queue-rs=queue-rs -t cli-diff-postgres -f server/Dockerfile-db server
docker build -t cli-diff-oidc oidc-simulator
docker build --build-arg FEATURES=fixture-clock -t cli-diff-rust -f queue-rs/polis-api/Dockerfile .
docker build -t cli-diff-nginx:local -f file-server/nginx.Dockerfile file-server
```

Choose an unused project and three unused ports. The images are explicit and
`up --pull never` prevents a test from silently changing them. The nginx image
is built from the production Dockerfile, including its route helpers and
the include-generation symlink. A stock nginx image is insufficient.

```sh
export COMPOSE_PROJECT_NAME=p027cli-diff-local
export P027_PORT_MIN=26201 P027_PORT_MAX=26203
export POLIS_RECOVERY_PG_PORT=26201 RECOVERY_PG_PORT=26201
export P027_HTTP_PORT=26202 P027_CONTROL_PORT=26203
export CLI_DIFF_NODE_IMAGE=cli-diff-node CLI_DIFF_POSTGRES_IMAGE=cli-diff-postgres
export CLI_DIFF_OIDC_IMAGE=cli-diff-oidc CLI_DIFF_RUST_IMAGE=cli-diff-rust
bash scripts/test-polis-cli-differential.sh \
  --binary polis-cli/target/debug/polis --output /tmp/cli-differential.json
```

The runner refuses an existing project and removes only its own containers and
volumes in `finally`, even on an assertion failure. No application services can
reach external providers: Node, Rust, Postgres, DynamoDB and the OIDC simulator
are on an internal network. A small gateway exposes loopback ports and forwards
only to the sealed proxy/control service. No real credentials or data are used.

`cases.py` explicitly names every implemented command. The running binary's
`schema` supplies the independent census. A new implemented command without a
scenario fails the run; planned leaf commands must still return exit 8 in both
modes. Parent commands that also perform an operation (such as `vote`) are
included. Local discovery, authentication, file operations and mounted-router
commands are included even when absent from a server registration inventory.
This is one scenario per command, not exhaustive option/identity coverage.
`vote` has one more, `vote important`: the same participant marks a second
statement important, and the stored rows must read agree for both, with
`high_priority` false for the first vote and true for the second.

The comparator ignores JSON object key order only. It retains all data/error
fields, types, arrays, IDs, timestamps, status/exit codes and downloaded file
hashes. It never drops fields, replaces IDs, sorts arrays, retries writes or
accepts a mismatch. The output lists differing JSON paths without secret values
or submitted text. `auth token` is compared privately in memory, never logged.

The gateway also records the actual response body bytes for successful `math
view` (whole and subset) and `api` scenarios, whose payloads are printed directly
under `data`. A separate numeric check parses the original wire and CLI stdout
number tokens as exact decimals, not binary floats. It catches parse/print drift
even when the same CLI binary makes the identical mistake in both phases.
Equivalent exponent/trailing-zero spellings are accepted; changed, missing,
additional or nonnumeric replacement fields fail. The generated PCA center
includes a value that exposed a one-bit parser drift without `float_roundtrip`.

Capture is bounded to 8 MiB per body and two responses, stays in memory, and
never rewrites the bytes forwarded to the CLI. Gzip is decoded with a bounded
output size. Missing, duplicated, truncated or oversized recordings fail the
check. Only numeric field counts, differing paths and body hashes enter the
`node_numeric_wire` / `rust_numeric_wire` reports. Other commands reshape their
payloads and retain the existing semantic comparison; they do not claim this
additional numeric wire coverage. The separate byte-replay corpus is untouched.

Generated test clocks, SQL timestamp defaults and server-generated identity
entropy are fixed *before* execution, not erased from results. They live only
in the test entry point and disposable database; the real handlers, access
checks and credential signing run unchanged. The explicit CLI `fixture-ids` feature similarly accepts a generated statement
UUID from `POLIS_CLI_FIXTURE_UUID` before a seed write. Default production builds
have no such override. This does not change OAuth randomness, authentication,
receipts, or the comparison. Using a normal binary deliberately fails the seed
receipt comparison; build the documented test variant.

Some commands need stored analysis artifacts absent from this small fixture.
Their rows are marked `missing-store`, the collective-statement exports among them;
the narrative export, whose routes this server version does not serve, is marked
`unserved`; malformed external-result imports
are marked `invalid-input`. Those rows verify empty/availability/refusal behavior only; they are
not successful export/import, provider, analysis or backend coverage. Planned
commands and local commands are likewise reported separately. Never turn a
connectivity/parser/authentication failure into a successful live scenario.

The real nginx reload helper receives `RUST_API_ROUTES` empty and then every
switch in `routes.json`, retaining the proxy container and its project-owned
routing volume. After old workers drain, the harness clears the access log
for each phase's independent counts. The route-template census rejects missing entries.
Selectors covering multiple paths also declare `paths` contracts; the runner
checks each path independently as well as the selector total. `votesRead`
exercises `vote list` and `vote mine` with empty and single-row results served
from Rust, then requires a Node handoff for each multi-row read. `postVotes`
shares the `/api/v3/votes` path and names its one method, POST. Its writer is
off in this fixture, so each vote POST reaches polis-api and hands back to Node
with its marked 502: both selectors count those handoffs, and neither claims
a Rust write. `postComments` does the same for `/api/v3/comments`: its writer
is off in this fixture, so the participant's comment POST hands back to Node,
and both it and `comments` count that handoff. Seeds use
`/api/v3/comments-bulk` and are not counted on either. `votesFamous` counts the participant's `vote famous` read: Node
answers it with the selector off; with the selector and its handler switch on it
reaches polis-api and hands back to Node, because the fixture's math has no
participant statistics or tick rows beside its main and mapping rows. The two
phases' CLI JSON must be equal.
The performance collector, metadata selection and Postgres report export selectors
exercise the real CLI reads, with every export subtype downloaded and hashed
through an anonymous CLI profile. The original signed-in format download retains
its explicit Node handoff because the Rust export subset excludes credentials.
A separate generated report without stored math covers the restricted summary,
participant and group exports. Populated comment/vote downloads run after the
CLI has written votes, retaining the shared vote convention and semantic checks.
Supplemental requests check GET/HEAD and query-bearing handoffs for the collector
and all seven export subtypes, plus authenticated empty metadata POSTs with and
without a query parameter. Each requires HTTP 200 and its declared content type;
collector and empty metadata responses also require their exact expected body.
The phases compare full body bytes, status and content type, reporting only
scenario names and differing fields under `reads`. Full HTTP header equivalence
remains the separate wire gate. Export subtypes have independent serving counts;
switches off require exact request totals and no Rust contact for every route.
Only the generated Compose fixture enables these process switches and independent
read pools; both backends explicitly use UTC for date-bearing CSV exports.

The current-participant, social-profile, bucket, location and participant-owned
CSV selectors exercise the corresponding CLI reads, including missing membership,
filtered profiles, owner bucket and absent-group cases. Their process switches
and independent read pools are enabled only in the generated Compose fixture.
The conversation HTML selector has supplemental HTTP scenarios because the CLI accepts
API paths only: GET and HEAD must serve from Rust, while a query parameter must
hand back to Node. Each case requires HTTP 200 and HTML, and compares status,
content type and full body bytes between phases. These are reported separately
under `pages`, without response values; complete header/wire equivalence remains
the separate byte gate. A fixed participation-page static service runs only on
its own port, preserving unrelated missing-static scenarios. Every route's exact
request count is also checked with switches off, with no Rust contact allowed.
Each entry requires an exact request count, a minimum number of sole Rust
HTTP200 responses, and an exact count of scoped Node handoffs with a reason.
These counts cover this generated fixture only. Unexercised routes explicitly
claim no CLI coverage. Named-location and retry chains are always handoffs,
never Rust successes. Added handoffs or lost positive coverage fail the run.
The raw byte replays remain the per-route behavioral oracle.

Cursor-based owner listing is a new contract without a Node counterpart. Its two
scenarios are reported separately in `rust_only`, never counted as byte or JSON
equality. With switches off they must return exit 8, `capability_unavailable`,
and the exact documented message; with switches on they must succeed and leave
the same downloaded artifacts. The owner CLI and PostgreSQL contract tests check
response shape, filtering, authorization and cursors. Authentication and other
server failures remain distinct. All existing Node-vs-Rust equality comparisons
and durable participation/administration assertions are retained.

The participation path stays unchanged. The fixture runs one bounded live CLI
request/flow at a time (unimplemented local commands run concurrently and must
make no HTTP requests), uses only the existing Node write routes, and adds no
production schema, pool, lock, queue, provider or Rust write. No load/isolation
performance claim follows from this functional test.

Dedicated administration cases are in `admin_cases.py`. After the existing
missing-store cases, `admin-seed.cjs` creates empty local analysis tables and one
generated completed-job record. The simulator's real admin claim and generated
local developer user exercise operator reads and queue admission. No worker is
started. Empty feeds, blocked mail, disabled operator endpoints, missing legacy
tables and permission refusals have separate scenario labels; none claims a
provider computation or delivery.

`admin-verify.cjs` independently checks durable database effects, including
participant attribution, subscriptions, agenda saves/removal, reports, allowlists,
account changes and job admission. It also verifies the existing star handler's
persisted row despite its error response. Output contains check names only.
Run native CI before the live loop: native tests rebuild the default binary;
rebuild `--features fixture-ids` afterwards, and keep that binary unchanged
through both phases.

The stack lifecycle, the per-actor CLI invocation, the comparator, the routing
counts and the phase loop live in `harness.py`. `run.py` holds the fixed
scenarios; `polis-cli/tests/fuzz/run.py` runs seeded generated sequences on the
same stack in three phases (Node, switches on, Node again as the A/A control)
through `scripts/test-polis-cli-fuzz.sh`.

### Generated sequence clocks

The fuzz entry point advances the fixture clock before each step using
`1700000010000 + (run_seed mod 86400000) + index * 10000` milliseconds.
All three phases use the same sequence. The base follows the generated fixture
rows; the stride exceeds the Node and Rust math caches' 3000 ms TTL.
The step barrier drains request effects before the next clock change.
Node's `/begin?clock=...` sets `Date`; the sealed gateway supplies
`X-Polis-Fixture-Clock` to fixture-enabled Rust requests. Rust scopes it to the
request future. Production Rust builds ignore this header; real timers and
request deadlines stay unchanged. Calls without a clock retain the historical
frozen replay clock. No committed recording is refreshed by this change.

`test-polis-cli-fuzz.sh --clock-mode within-window` deliberately keeps one
seed-derived instant throughout each phase. It reports the existing shared
math-cache difference through the known-differences registry, with the same
zero bound; this mode is a diagnostic, not an equivalence pass.

`report_comments.py` exercises the new report-view URL separately from the CLI
command census. For anonymous and owner requests at `mod_gt=-2,-1,0`, the disabled
selector must send GET/HEAD to Node and return its existing 404. With the selector
and handler enabled, all twelve requests must be served by Rust without a Node
handoff. Each GET must match the exact compact UTF-8 bytes of the legacy Node
report-field projection, retaining row/property order and absent fields; HEAD
must retain GET status/content type with an empty body. The six legacy oracle
reads still hand to Node in the enabled phase. These tests change no route or
client behavior and do not claim the absent Node URL is an equivalent API.
