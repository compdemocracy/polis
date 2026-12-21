# polis-api

A small Rust program that answers one API request, `GET /api/v3/math/pca2`,
the request every open conversation page makes every few seconds to fetch the
latest opinion-group map. Today the Node server answers it. This program
answers it with the same bytes, so that request can move off Node without any
client noticing.

It is the first piece of moving Node routes to Rust one at a time. Nothing
else moves.

## Is it on?

Only if you turn it on. Two switches, both off by default:

1. Start the program: set `POLIS_API_START=1` for the normal web deployment,
   or explicitly start the `polis-api` Compose service in a local stack.
2. Tell nginx to send it the route: `RUST_API_ROUTES=pca2` in the
   deployment environment. Use the drained switch helper described in
   `file-server/nginx/README.md` for a live change.

With `RUST_API_ROUTES` unset (production today), nginx's rendered config is
the same as before this change and every request goes to Node. With it set,
only GET and HEAD requests on the exact path `/api/v3/math/pca2` that carry
no body (no `Content-Length`, no `Transfer-Encoding`) go to polis-api. Every
other method on that path (OPTIONS, POST, ...) and any request with a body go
to Node before nginx reads any of it, so Node's own body parsing and non-GET
answers are unchanged. For the requests polis-api gets, Node answers instead
whenever polis-api fails **before it starts its response**:

- the polis-api container is absent, restarting or gone (nginx looks it up
  per request through Docker's DNS, so nginx itself always starts);
- polis-api does not connect within 2 seconds or answer within 5;
- polis-api answers 502, which it does whenever its database fails it (no
  connection, no free pool slot within 2 seconds, a statement over its
  3-second timeout, any query error), for any path other than the exact
  route, and for a request body it does not model (a `Content-Encoding`, a
  non-UTF-8 charset, multipart), which nginx does not send it anyway.

That fallback ends once polis-api has sent its status line and headers
(nginx does not buffer the answer). A reply cut short after that point, for
example by the process dying mid-body, reaches the client truncated (shorter
than its `Content-Length`, or chunked without its end); the client sees a
failed request, and the page's next poll a few seconds later is a new request
that falls back as above. polis-api's own 500 answers pass through, as Node's
would.

No value of these settings stops nginx: an unknown route name, an upstream
that is not `host:port`, a resolver that is not a list of addresses, or any
rendered configuration that `nginx -t` refuses is logged as an `ERROR
RUST_API_...` line and leaves every route on Node. A route named twice is
rendered once. `nginx-routing.sh` checks all of this against stub upstreams,
in CI, including the truncated-reply limit.

## Before turning it on anywhere real

- **Database transport.** Production compose defaults to verified TLS and the
  bundled RDS certificate authorities. Set `POLIS_API_DB_HOST_ALLOWLIST` to the
  exact database hostname. Missing trust or a mismatched hostname fails closed.
  Local stacks with non-TLS Postgres must explicitly select their development
  transport; the web deployment refuses that transport.
- **Which database.** Like Node's read pool, it reads `READ_ONLY_DATABASE_URL`
  when that is set and not empty, else `DATABASE_URL`
  (`POLIS_API_DATABASE_URL` overrides both).
- **Database login.** It uses the same login as Node's read pool. A dedicated
  read-only login (SELECT on `zinvites`, `math_main`, `comments` only) is a
  separate credential and grants configuration. The common pool always sets
  its sessions read-only.
- **`NODE_ENV`.** The image defaults to `production`, as the server's prod
  image does, and the shared env file overrides both alike. The error pages
  depend on it.
- **Logs.** One JSON line per request on stdout, in the shape of the server's
  `http_request` log: method, path (no query string), status, duration and
  whether the math came from the cache. With the switch on, pca2 requests
  appear here instead of in the server's log, and the server's in-memory
  `pcaGetQuery` metric stops counting them.
- **Through nginx.** The byte replay talks to Node and polis-api directly.
  An on/off replay through nginx-proxy itself has not been run yet.

## What "the same" means

Not "equivalent JSON": the same status line, the same headers in the same
order with the same capitalisation, and the same body bytes, including the
gzip-compressed bytes and how they are split into HTTP chunks. Only the
`Date` header can differ, when two answers fall in different seconds.

The proof is a replay (`conformance/run.sh`). It starts the sealed test stack
the API recordings were made with, runs Node and polis-api side by side on
the same database, sends every recorded pca2 request (344 of them, from the
pinned public-fixture archive `server/characterization/artifacts/baseline.json.gz`)
to both as identical raw bytes, and compares the two raw answers with nothing
removed or rewritten. A further set of generated requests covers what the
recordings do not: labelled entity tags, HEAD, OPTIONS, other methods,
gzip and deflate subsets, redirects, malformed parameters and bodies,
HTTP/1.0, a request with no Host header.

## How it works

The route's behaviour is spread over several layers of the Node server; this
program reproduces each one that changes the answer:

- **The middleware chain** (`route.rs`): the HTTPS redirect, body parsing,
  default headers, CORS, OPTIONS, the old `zid` redirect, parameter checks
  and their exact error pages, then the route itself: math tick or
  `If-None-Match` (the entity tag is `"<math_env>-<tick>"`), 304 answers,
  the `keys` subset, and the stored gzip body.
- **Express's own rules** (`route.rs`): how `res.send` and `res.json` set
  `Content-Type`, `Content-Length` and a weak `ETag`, when a request counts as
  "fresh" (304), and the compression middleware's choices.
- **The math read** (`pca.rs`): the same three-second caches, the same
  reshaping of the stored math (`processMathObject`,
  `ensureCompletePcaStructure`) and the same backfill of comment ids for a
  conversation without math.
- **JavaScript's details** (`js.rs`): object key order, number printing and
  string escaping, which decide the JSON bytes.
- **Node's compressor** (`compress.rs`, `vendor/node-zlib`): Node ships its
  own copy of zlib, which compresses differently from the standard one, so its
  source (pinned to Node v22.23.2) is compiled in. Why vendored: with stock
  zlib the same JSON gives different gzip bytes.
- **Node's HTTP writer** (`http.rs`): the `Date`, `Connection` and
  `Transfer-Encoding` lines Node adds. This is why the program does not use
  hyper or axum: they normalise header names, and this route sends both `Etag`
  and `ETag` spellings depending on the path.

## The database

Three read-only queries (`db.rs`), each with a typed result: conversation
code to conversation id, the `math_main` row for `(conversation, MATH_ENV)`,
and the approved comment ids. The session is set read-only, every statement
has a timeout, and connections are retired after a fixed lifetime. Connections use
this workspace's shared transport rules (`queue-rs/src/jobs/transport.rs`):
verify-full TLS to listed hosts, a Unix socket, or plain TCP to loopback.
`docker-internal` (plain TCP to named hosts) exists for the dev and test
compose stacks, whose Postgres has no TLS.

## Configuration

It reads the Node server's env file, so these match Node: `MATH_ENV`
(required; there is no default, as in Node), `READ_ONLY_DATABASE_URL` and
`DATABASE_URL`, `DD_ENV` (the log's `env`), `DEV_MODE`, `NODE_ENV`,
`DOMAIN_OVERRIDE` (when set, every `/api/v3` answer carries the CORS headers),
`USE_NETWORK_HOST`, `CACHE_MATH_RESULTS`. Like Node, it answers a request from
any origin: the CORS headers are `Access-Control-Allow-Origin: *` with the
allowed headers and methods, and no credentials header (`cors.rs`).
It refuses to start if `POLIS_REACHABLE_ERROR_HANDLER` is on, because it only
implements Node's default error pages.

Its own settings: `POLIS_API_DATABASE_URL` (else `DATABASE_URL`),
`POLIS_API_DB_TRANSPORT` (`tls` default, `local`, `loopback`,
`docker-internal`), `POLIS_API_DB_CA_FILE` and `POLIS_API_DB_HOST_ALLOWLIST`
(tls), `POLIS_API_DB_PLAIN_HOSTS` (docker-internal),
`POLIS_API_DB_PASSWORD_FILE`, `POLIS_API_DB_POOL` (8),
`POLIS_API_DB_ACQUIRE_TIMEOUT_MS` (2000), `POLIS_API_DB_STATEMENT_TIMEOUT_MS`
(3000), `POLIS_API_DB_MAX_LIFETIME_MS` (300000, after which a connection is
replaced), `POLIS_API_LISTEN`
(`127.0.0.1:5100`; the image uses `0.0.0.0:5100`). `GET /health` reports
database reachability and counts; it is not routed by nginx.

`POLIS_API_PCA_CACHE_ENTRIES` (default 300; positive integer) and
`POLIS_API_PCA_CACHE_BYTES` (default 201326592, or 192 MiB; nonnegative integer)
bound one per-process LRU cache of conversations, each holding its latest math
and presentation bodies. Blank settings use their defaults; invalid values
refuse startup. `CACHE_MATH_RESULTS=false` limits it to one conversation while
the byte bound still applies. Other route caches retain their existing limits.

The byte charge counts parsed object capacities, gzip bodies, allocation padding
and entry metadata; shared math/presentation storage is counted once. It is not
process RSS: active responses, temporary builds and allocator retention are
outside this budget. The default leaves 320 MiB of a 512 MiB container for those
and other process memory, without guaranteeing a resident-memory ceiling.
Conversations leave in least-recently-used order until both bounds hold. An
oversized conversation is served without retaining it; an oversized presentation
also drops its source. `0` retains no bodies, so every request reads the full math
row, parses and rebuilds it, including gzip. Very small budgets repeatedly rebuild
larger conversations; sets just above either limit can miss on every cyclic poll.
A byte setting above the container memory limit is accepted silently: container
limits are external to configuration parsing, and such an override can remove
memory protection. Choose explicit overrides with room for memory outside the
cache. `/health.pcaCache` reports entries, accounted bytes, both limits, and
cumulative entry/byte evictions and oversized admissions.

The cache keeps only the latest generation per conversation and math
environment. It ignores cache-busting query parameters. After three seconds,
a reusable row is checked against its committed `math_tick`; an unchanged
generation renews freshness while sharing the parsed body and gzip bytes.
No-row templates and clock-dependent rows are rebuilt after expiry.

A pool slot belongs to the database operation, not to the request waiting
for it: a request that is abandoned (its 30-second deadline, a dropped
connection) keeps its slot until the statement or connect has really ended,
so at most `POLIS_API_DB_POOL` operations run and at most that many idle
connections are kept.

## Known differences from Node (none reached by any recorded request)

- **The math cache is not shared.** Node's 3-second math cache is shared
  with participationInit, reports and nextComment. A report can put an empty
  presentation there that Node's pca2 then serves as a 200 for up to 3
  seconds, where polis-api, which sees only pca2 requests, answers 304. The
  difference lasts at most one cache window, and real generations carry the
  same entity tag on both sides.
- **Odd paths.** nginx matches the normalised path (`//pca2`, `%70ca2`) but
  forwards the raw one. polis-api answers 502 for anything but the exact
  path, so Node answers those requests as it always has; only a client
  talking to polis-api directly sees the 502.
- **Whitespace.** Trimming follows JavaScript's whitespace (U+FEFF counts,
  U+0085 does not), as Node's `trim()` and `parseInt` do.
- **Database failures** are 502s here, so nginx asks Node, which answers
  with whatever its own database gives it. Node prints the Postgres error's
  fields in a 500 body; polis-api never prints database error text.
- With `NODE_ENV` other than `production`, an unparseable JSON body gets
  Node's stack trace on Node and a plain message here.
- A `math_main.data` value that is not a JSON object (no writer produces one)
  is answered 500 here.
- Request bodies over 1 MB, chunked request bodies and multipart bodies are
  refused or ignored; Node accepts up to 50 MB. A body with a
  `Content-Encoding` or a non-UTF-8 charset is answered 502. nginx sends
  polis-api no request with a body, so none of these is reachable through
  it; the route reads no body field that a client sends in practice.
- A request head this process cannot parse (a header value that is not
  UTF-8, more than 128 header lines, a control byte in a value, a header name
  that is not a token, a `Content-Length` that is not a number or two that
  differ, an unknown HTTP version, a head over 1 MB) is answered 502 and the
  connection closed, never dropped; on `POST /api/v3/votes` and
  `POST /api/v3/comments` the 502 is marked as a hand-back. Node reads some of
  these (a value with bytes above 127, more than 128 headers) and answers
  them; through nginx the 502 gives them to Node.

## Running the checks

```sh
cd queue-rs
cargo fmt -p polis-api --check
cargo clippy --locked -p polis-api --all-targets -- -D warnings
cargo test --locked -p polis-api
POLIS_API_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:25462/scratch \
  cargo test --locked -p polis-api --features db-tests   # a throwaway Postgres
# `make check-polis-api` runs these database tests a second time on the shape
# of an installation whose database predates the migrations
# (tests/older_database_shape.sql; see docs/local-checks.md).
cd ..
queue-rs/polis-api/conformance/nginx-routing.sh      # needs Docker
# Byte-for-byte replay (needs Docker and the local characterization images;
# see the header of run.sh):
docker build --build-arg FEATURES=fixture-clock -t x54pca2-polis-api:conformance \
  -f queue-rs/polis-api/Dockerfile .
docker build -t x54pca2-postgres:local -f server/Dockerfile-db server
COMPOSE_PROJECT_NAME=p027x54pca2-$(openssl rand -hex 3) \
P027_PORT_MIN=25479 P027_PORT_MAX=25481 POLIS_RECOVERY_PG_PORT=25479 \
P027_HTTP_PORT=25480 P027_CONTROL_PORT=25481 \
  queue-rs/polis-api/conformance/run.sh result.json
```

The `fixture-clock` feature exists only for the replay: the test stack
freezes Node's clock, and a build with this feature can freeze its own the
same way (`POLIS_API_FIXTURE_CLOCK`). The default build cannot.
A fixture-clock build also honours a per-request `X-Polis-Fixture-Clock` header
(milliseconds), token checks included, so the differential harness can advance
the clock one step at a time; the default build ignores the header.

## Credits

The HTTP compatibility work started in draft PR #2741 (`server-rs`): the
compression negotiation (`negotiate.rs`), the CORS rules (`cors.rs`) and the
vendored Node zlib come from there. This crate moves it into the `queue-rs`
workspace, onto the shared database transport, and up to the route's current
behaviour on `edge` (labelled entity tags, the comment backfill, the reshaping
guards).

## Client-data proof for route changes

Every route change also runs the independent CLI differential workflow. It
executes the real command census on identical generated inputs with the Rust
switches off and on, compares complete JSON data and exits, and requires
positive serving evidence rather than counting Node fallback as Rust coverage.
Add each new switch and its CLI scenarios to
`polis-cli/tests/differential/routes.json`; the route-template and command
censuses refuse omissions. Run `scripts/test-polis-cli-differential.sh` after
iteration; build instructions and scope are in
`polis-cli/tests/differential/README.md`. This does not replace the byte replay.


## Owner conversation list (opt-in)

`GET /api/v3/owner/conversations` is a **new contract**, separate from Node's
`/api/v3/conversations`. It lists only conversations whose exact owner is the
verified OIDC user's local UID. Site moderators and administrators receive no
ownership bypass. There is no user or participant creation, token minting,
participant-token support, or cookie authentication in this endpoint.

Both gates are off by default. Set `POLIS_API_OWNER_LIST=1` in the Rust process,
and add `owner-conversations` to nginx's `RUST_API_ROUTES` only after configuring:

- `AUTH_ISSUER` and `AUTH_AUDIENCE`, matching the OIDC access-token configuration.
- `POLIS_API_OWNER_JWKS_FILE`: a mounted, operator-reviewed public JWKS snapshot,
  at most 64 KiB and 32 keys, with unique nonempty key IDs. RS256 signatures,
  issuer, audience, required expiry, optional not-before and subject are checked.
  No URL or UID supplied in the token is trusted. Unknown keys fail closed.
  This snapshot is read once; rotate it and restart before switching issuer
  keys. The process makes no network calls to an identity provider.
- `POLIS_API_OWNER_DATABASE_URL`: an explicit read database DSN, using the same
  transport/CA/host allowlist settings as the math pool. Provision the mounted
  JWKS and DSN through a deployment-specific compose override or service config;
  the default compose file does not enable or supply them.

An existing `oidc_user_mappings` row joined to a user is required. Sign in through
Node first if the identity has not yet been mapped. Verified but unmapped users
receive 403. Invalid/missing credentials receive 401. Database failures and busy
admission receive 503 with no internal diagnostics. nginx never falls back to
Node for this new endpoint; an unavailable route cannot silently return an
older unfiltered list. Only bodyless GET/HEAD requests are routed; other methods
receive 405. HEAD has the GET headers with no wire body. Responses are JSON with
`Cache-Control: no-store` and `Vary: Authorization`.

Query parameters (duplicates and unknown parameters are errors):

| Parameter | Contract |
| --- | --- |
| `sort` | `newest` (default) or `oldest`, ordered by creation milliseconds then internal ID, both in the same direction |
| `min_participants` | Nonnegative signed 32-bit integer, default 0; filters the stored conversation counter |
| `search` | Case-insensitive literal topic substring, at most 200 Unicode characters; `%` and `_` are literal |
| `is_active`, `is_draft` | Optional exact `true` or `false` |
| `limit` | 1–500, default 100 |
| `cursor` | Opaque `next_cursor` from the prior page with the same owner and filters; page size may change |

The response has `scope: "owner"`, `sort`, `conversations`, and
`pagination: {limit, has_more, next_cursor}`. Each row contains
`conversation_id`, `topic`, `description`, `created`, `modified`,
`participant_count`, `is_active` and `is_draft`. Nullable stored values stay null,
except missing creation time and participant count become zero. Each conversation
appears once using its earliest-created public code (lexical code breaks ties);
conversations without a code are omitted. Rows omit owner identities and download keys. The cursor encodes an
owner-bound position and is not encrypted. Page selection uses a tuple cursor and fetches one extra row, without
an offset scan or full count. The cursor is an encoded position, not a signed
capability: every page independently verifies identity and applies owner filters.
Do not edit it. Pagination is not a frozen snapshot; concurrent ownership or
filter changes can change membership. Participant count is the stored counter,
not a freshly recomputed count of distinct people.

The owner list has its own two-connection read-only pool, 250 ms acquire limit,
1 s statement timeout and two admitted requests. Excess work sheds with 503;
cancellation does not release running database/signature work early. It never
borrows the participation or math pool, writes rows, or holds a connection over
an external call. This bounds the new process's work; it is not a claim that
sharing a database server or host has zero resource cost. Use a read replica
when sizing that cost. The PostgreSQL contract test parks every owner-pool slot,
proves another pool still answers, and verifies self-shedding and recovery.

The existing CI commands (`cargo test --locked -p polis-api --features db-tests`
and `conformance/nginx-routing.sh`) cover this contract, signed-token failures,
exact owner filtering, tied-time traversal, literal search, cursor binding,
read-only sessions, pool saturation, and switch off/on behavior. Node byte
recordings are not applicable to this new endpoint; existing pca2 parity remains
a separate check.


## Comment reads

`POLIS_API_COMMENT_READS=1` enables bodyless GET/HEAD `/api/v3/comments`.
It requires `POLIS_API_COMMENTS_DATABASE_URL` for conversation lookup and rows.
Pagination and moderator checks use the separate `READ_ONLY_DATABASE_URL` pool,
falling back to the comments DSN when unset. The pools have two and one connections,
a 100 ms acquisition deadline and a 1 s statement deadline; sessions are read-only.
They never borrow the vote, comment-write or next-statement pools. This bounds
waiting within this process; it does not prove shared database load isolation.

In Compose the `polis-api` service gives `POLIS_API_COMMENTS_DATABASE_URL` the
box's own `DATABASE_URL` unless the key is set, as the shadow's read lane does, so
the deploy's env document never carries a database credential for it.

Both the process flag and nginx's `RUST_API_ROUTES=comments` remain off by default.
Plain lists retain their existing participant-token admission. Moderation lists
also admit already-mapped OIDC users through the existing static JWKS verifier
(`POLIS_API_READ_JWKS_FILE`, `AUTH_ISSUER`, `AUTH_AUDIENCE`, `AUTH_NAMESPACE`).
Verified users use Node's site-moderator predicate and configured `ADMIN_UIDS`.
No identity claims from query parameters confer authority. A Cookie header is
ignored, as Node ignores it: Node reads no cookie. Unsupported
credentials, absent mappings, report enrichment, provider-dependent `mod_gt`
values and failures retain the 502 handoff to Node; no user or membership is created.

For `moderation=true`, callers without moderator rights get active, unmuted,
participant-visible statements and the plain fields. Requested vote counts remain.
Moderators retain the moderation fields and whole list. Counts pass through the
shared storage convention boundary, matching the server's current constant source;
invalid and NULL values do not become passes. Any storage convention migration
must update both services together, without changing wire or export declarations.

The legacy SQL behavior is preserved: plain lists order only by created; moderation
lists have no imposed ordering, ignore tids, and paginate the vote-bucket join
before merging counts. Count and row filters retain Node's distinct modIn/mod_gt
semantics. Count, authority and row reads remain separate observations, including
replica lag; no snapshot consistency or deterministic unordered-row claim is made.

`conformance/comments-run.sh` replays all 396 archived requests against fresh Node
and Rust, then 42 additional moderation count/filter/page requests. The six actor
moderation cases must be served by Rust, including anonymous, bound participant and
foreign-owner callers. Results contain fresh Node/Rust raw response recordings for
these cases. Status, headers, field/array order and body bytes compare exactly;
only Date-only pairs may retry, with retries counted. The committed general archive
is unchanged. `conformance/nginx-routing.sh` covers off/on, method/body guards and
moderation query/credential forwarding and the 502 fallback. This is generated
fixture conformance, not production-load or activation approval.

## Anonymous next-statement reads

`POLIS_API_NEXT_COMMENT_READS=1` and nginx's `RUST_API_ROUTES=nextComment`
are separate gates, both off by default. The process requires an explicit
`POLIS_API_NEXT_COMMENT_DATABASE_URL` primary read DSN. Bodyless GET/HEAD
requests may carry only `conversation_id`, `without`, and `initial_tid`.
Authorization, language and identity parameters, unknown parameters,
other methods and request bodies stay with Node; a Cookie header is ignored, as
Node ignores it. No participant resolution,
translation, topical-storage call or write is performed by this Rust branch.

The legacy participation client's form is read too. It sends
`not_voted_by_pid` (its participant number, or minus one before it has
one) and `limit=1` beside `conversation_id`, `lang` and `without` (sent as
`without[]`). Node reads no `limit` on this route, so any value is ignored
here. Minus one names no participant and reads as the plain anonymous read.
Node resolves a participant number through `resolve_pidThing` and then
prefers the token's participant (`req.p.pid ?? req.p.not_voted_by_pid`); with
no token it trusts the number as sent. Rust does not: a participant number is
served only beside a verified participant token (`POLIS_API_PARTICIPANT_READS`)
and only when it is that token's own participant, and is otherwise handed back
as `pid_parameter`. So is any other spelling: one Node's `parseInt` reads
its own way (`01`, `1.5`, `5abc`, `-2`), and a repeat or an array, which
Node reads as no number at all (the anonymous read).

Normal weighted selection requires `TOPICAL_COMMENT_RATIO=0` in both Node and
Rust. Preserve the same value when configuring the processes. Any other Rust
value hands normal selection to Node. `initial_tid` bypasses topical selection
in Node and can be served independently of that setting. The response retains
Node's visibility rules, created-only ordering, 999-candidate cap, zero-weight
fallback, `randomN`, initial status, count semantics and empty translations.
The initial branch retains Node's negative participant sentinel in eligibility
reads; it never resolves or creates a participant. Committed math priorities
have a bounded three-second process-local cache keyed by math environment and
conversation. On expiry, one database exchange checks the committed tick and
returns only `data->'comment-priorities'` when it differs. An unchanged tick
renews the existing parsed allocation. Concurrent admitted reads share one
refresh and its success, absence or failure; errors and absent rows are not
cached. A joiner waits at most the acquisition plus statement budget (51 ms),
and never beyond its remaining 75 ms handler deadline. Sharing happens inside
the existing next-statement pool lease: a caller refused by pool admission
never joins a flight, and a joiner retains its own slot while waiting. No
other route or pool uses these flights. Independent process caches
and concurrent database publications can observe different generations; static
fixture byte proof is not a concurrent-publication equivalence claim.

This participation route has its own two-connection read-only pool, a 1 ms
acquisition budget, 50 ms statement limit and 75 ms total database-work deadline.
It does not borrow math, owner-list or comment-list slots. Cancelled callers
retain their slot until the blocking operation finishes. Unsupported requests
hand back before pool admission; errors, saturation and deadlines return 502
for nginx's Node fallback. Nginx connect/send/read timeouts are each 100 ms;
these are per-operation bounds, not one combined end-to-end timeout. Once
response headers have been sent, the general mid-response fallback limitation
still applies. `/health` exposes `nextCommentServed` and `nextCommentFallback`
separately; a fallback counts as Node work, never a Rust implementation.

The existing CI format, lint, database-test, build, image and nginx checks cover
this branch. Database tests occupy all slower-route pool slots before checking
that nextComment answers, then fill its dedicated pool and verify prompt
handoff. These checks do not establish zero shared-host or database contention.

`conformance/next-comment-run.sh` records unchanged Node and Rust raw HTTP bytes
against the existing generated SQL and real-engine fixtures. It rejects an
eligible successful request falling back, counts all boundary handoffs, and
writes both raw recordings and a result summary. A fixture-clock build accepts
`X-Polis-Fixture-Seed` to match the recorder's seeded entropy; production builds
ignore it and use the normal random generator. No response bytes are normalized;
Date-only differences trigger a counted repeat of the same pair.

The same entry point runs paired nginx-off/on latency measurements with fresh
connections, alternating order, 20 warmups and 200 measurements per boundary.
It also checks a peer that accepts but sends no headers, proving the 100 ms read
timeout hands back to Node. Set `POLIS_API_NGINX_IMAGE` to a locally built image
from `file-server/nginx.Dockerfile`; both proxies use that exact image and route
configuration. The report describes local fixture-network latency, not deployed
network latency or a live participation-load campaign.

### Existing participant reads

Comments and nextComment can serve Node-issued anonymous and standard-user
participant credentials with `POLIS_API_PARTICIPANT_READS=1`, in addition to
their existing process and nginx route switches. All remain off by default.
Configure the participant key pair as described below and set
`POLIS_JWT_ISSUER` / `POLIS_JWT_AUDIENCE` to Node's exact values. The verifier
uses the public key loaded at startup. `POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE`
is no longer read.

The shared polis-auth verifier requires an exact conversation-code binding and
an existing matching `(zid, uid, pid)` membership. PID zero is supported. XID,
provider bearer tokens, identity query overrides, missing participants,
other-conversation tokens, Treevite and unsupported shapes return the counted
502 handoff to Node. An already-voted `initial_tid` also hands back to Node;
ordinary selection excludes existing votes and returns currentPid. No participant,
user, invite or token is created. Signed-in comments support the same public
projection; moderation uses the verified moderator rule described above and report views remain with Node.

Membership reads use the route's existing bounded read-only primary pool;
nextComment retains its own two slots, 1 ms admission, 50 ms statements and
75 ms total database-work deadline. Slower route pools do not supply its slots.
This does not eliminate shared-host CPU or database contention. Health reports
`participantServed` and `participantFallback` for credential-bearing requests to
these two routes, alongside the existing nextComment counters.

Generated-fixture proof: `queue-rs/polis-api/conformance/participant-run.sh`.
Its test-only control wrapper invokes Node's actual JWT issuers, exports only the
ephemeral public key, and leaves product handlers and the existing recorder
unchanged. Node responses are recorded and compared as complete HTTP bytes;
Date-only retries and Node handoffs are counted separately. Existing anonymous
conformance commands still run with participant serving disabled.

### Connection probe

`POLIS_API_CONNECTION_READS=1` and nginx `RUST_API_ROUTES=testConnection`
opt into bodyless GET/HEAD `/api/v3/testConnection`. Both switches default off.
The request/response types live in `polis-contracts::connection`, which the CLI
already consumes. The response is Node's `{"status":"ok"}` and its normal HTTP
middleware bytes, including HEAD, conditional requests and compression. Like
Node, this probe is exempt from the HTTPS redirect and proves connectivity only.
It performs no database query, provider call, participant resolution or write.
Query parameters, credentials, cookies, bodies and unsupported methods hand back
to Node and are counted separately in `connectionServed`/`connectionFallback`.
Nginx uses the same 100 ms per-phase fallback limits as nextComment. Full response
bytes are recorded by `conformance/connection-run.sh`; Date-only retries and
handoffs are reported separately. This adds no participation pool or database work.

### Crawler policy

`POLIS_API_ROBOTS_READS=1` and nginx `RUST_API_ROUTES=robots` opt into bodyless
GET/HEAD `/robots.txt`. Both default off. Types are shared with the CLI through
`polis-contracts::robots`. The body and headers match Node, including its existing
application/json content type for this text body, and no API CORS headers.
The normal HTTPS redirect still applies. Unknown queries, credentials, cookies,
bodies and unsupported methods use counted Node handoffs. Health exposes
`robotsServed` and `robotsFallback`. The handler performs no database/provider
work and adds no participation pool. `conformance/robots-run.sh` records complete
Node/Rust response pairs, separately counting Date-only retries and Node work.

### Database probe

`GET`/`HEAD /api/v3/testDatabase` is staged behind `POLIS_API_DATABASE_READS=1`
and nginx's `RUST_API_ROUTES=testDatabase`, both off by default. Set
`POLIS_API_DATABASE_PROBE_URL` to the same primary database Node probes.
The route runs Node's `select uid from users limit 1` before answering with
`polis-contracts::database::Response`. An empty users table still succeeds.
It has a separate one-connection read-only pool (15 ms acquire, 50 ms statement,
75 ms caller deadline), never the comments or next-statement pool. Cancelled
queries retain their pool slot until the blocking operation finishes.
Database errors/timeouts and unsupported credentials/cookies/query/body/method
shapes hand back to Node and increment `databaseFallback`; served responses
increment `databaseServed`. Node retains its own database-error contract.
Run `queue-rs/polis-api/conformance/database-run.sh result.json` against the
isolated fixture stack to record and compare complete Node/Rust HTTP bytes.

### Context names

`GET`/`HEAD /api/v3/contexts` is staged behind `POLIS_API_CONTEXTS_READS=1`
and nginx's `RUST_API_ROUTES=contexts`, both off by default. Shared types are
`polis-contracts::contexts::{Request, Context, Response}`; nullable names and
Postgres ordering are preserved. Only public contexts are selected.

`POLIS_API_CONTEXTS_DATABASE_URL` supplies an independent primary auth pool;
context reads use a second pool on `READ_ONLY_DATABASE_URL` when configured,
otherwise that primary. Each pool has one read-only connection, a 15 ms acquire
limit and a 50 ms statement limit; the full route has a 75 ms caller deadline.
Neither uses participation pools. All failures hand back to Node and increment
`contextsFallback`; responses increment `contextsServed`.

Requests without credentials use Node's optional-auth behavior. Signed-in reads
reuse the participant verifier and existing exact membership resolution, with
no XID/treevite/creation path. OIDC reads reuse the owner-list RS256 verifier,
configured with `POLIS_API_READ_JWKS_FILE`, `AUTH_ISSUER`, `AUTH_AUDIENCE` and
`AUTH_NAMESPACE`. Only an existing user mapping with a required email claim is
admitted; unmapped identities and unsupported credentials go to Node, which
retains its user-creation and auth-error behavior. Non-exact Bearer schemes,
cookies, query parameters, bodies and unsupported methods also go to Node.

The generated-fixture replay is
`queue-rs/polis-api/conformance/contexts-run.sh result.json`; it retains complete
Node/Rust response bytes for anonymous, participant and OIDC reads and fallback
boundaries. Authentication never downgrades an invalid supplied token to an
anonymous Rust response.

### Site domain whitelist

`GET`/`HEAD /api/v3/domainWhitelist` is staged behind
`POLIS_API_DOMAIN_WHITELIST_READS=1` and nginx route `domainWhitelist`, both off
by default. Shared types are in `polis-contracts::domain_whitelist`.
The hybrid reader now exposes the verified UID: participant claims require
exact existing membership; OIDC uses the existing mapping and ignores a token's
UID claim. This route requires a verified identity; missing credentials and
unsupported auth paths hand back to Node, never anonymous success.

`POLIS_API_DOMAIN_WHITELIST_DATABASE_URL` supplies two independent primary
read-only pools for auth and policy, each one connection (15 ms acquire, 50 ms
statement), with a 75 ms route deadline. Participation pools are not borrowed.
The query selects only the authenticated user's site. Missing/null policies
become the empty string, as in Node. Duplicate policies hand back because
Node's unordered first-row choice is not a deterministic contract.
`domainWhitelistServed` and `domainWhitelistFallback` count route outcomes.
Run `queue-rs/polis-api/conformance/domain-whitelist-run.sh result.json` for
complete HTTP byte replay with participant/OIDC and policy boundary cases.

### Empty metadata questions

`GET`/`HEAD /api/v3/metadata/questions?conversation_id=...` stages only the
empty result behind `POLIS_API_METADATA_QUESTIONS_READS=1` and nginx route
`metadataQuestions`, both off by default. Shared request/question/response types
are in `polis-contracts::metadata_questions`. Populated rows hand back to Node,
which owns their cached conversation-ID enrichment. Invite-code parameters,
unknown/duplicate parameters and unsupported auth also hand back and are counted.

The existing hybrid verifier now accepts an optional requested conversation;
participant tokens must match it exactly before resolving membership. OIDC still
requires an existing user mapping, with no creation. Anonymous reads are allowed
as Node's optional middleware permits. Missing conversations hand back.

`POLIS_API_METADATA_QUESTIONS_DATABASE_URL` supplies an independent primary auth
and ID-resolution pool. Data uses a second pool on READ_ONLY_DATABASE_URL when
configured. Each is one read-only connection, 15 ms acquire/50 ms statement,
with a 75 ms whole-route deadline; no participation pool is borrowed.
`metadataQuestionsServed`/`metadataQuestionsFallback` report outcomes.
Run `queue-rs/polis-api/conformance/metadata-questions-run.sh result.json` for
raw HTTP comparisons, including populated-row and cross-conversation handoffs.

### Empty metadata answers

`GET`/`HEAD /api/v3/metadata/answers?conversation_id=...` stages empty results
behind `POLIS_API_METADATA_ANSWERS_READS=1` and nginx route `metadataAnswers`,
both off by default. `polis-contracts::metadata_answers` shares request and
response types. A canonical integer `pmqid` filter is supported; zero retains
Node's unfiltered semantics. Duplicate/malformed/unsupported parameters hand
back. Populated responses remain Node work because of cached conversation-ID
enrichment; this is not a complete replacement of the legacy route.

The scoped hybrid verifier and existing identities are reused. Independent
primary auth/ID and replica-capable metadata pools are configured by
`POLIS_API_METADATA_ANSWERS_DATABASE_URL` and optional READ_ONLY_DATABASE_URL.
Each has one read-only connection, 15 ms acquire/50 ms statement limits; the
whole route has a 75 ms deadline. No participation pool is borrowed.
`metadataAnswersServed`/`metadataAnswersFallback` count outcomes. Replay:
`queue-rs/polis-api/conformance/metadata-answers-run.sh result.json`.

### Aggregate metadata

`GET`/`HEAD /api/v3/metadata?conversation_id=...` uses required hybrid auth,
reusing verified participant membership or existing OIDC mappings. Both
`POLIS_API_METADATA_READS=1` and nginx route `metadataRead` default off.
Request/response types live in `polis-contracts::metadata_read`.

Empty questions return `{}`. Populated results preserve numeric property order,
nullable labels, inactive rows, unselected arrays and Node's scalar participant
assignment. Duplicate choices, orphaned/malformed data, nonpositive IDs and more
than 1,000 rows in any input table hand back to Node, as do invite parameters,
unsupported auth and request shapes. No cache or user/participant creation occurs.

`POLIS_API_METADATA_DATABASE_URL` configures a separate primary auth/ID pool;
metadata uses an independent pool with optional READ_ONLY_DATABASE_URL. Both use
one read-only connection, 15 ms acquire and 50 ms statement limits, under a 75 ms
whole-route deadline. No participation pool is borrowed. Outcomes are counted by
`metadataReadServed`/`metadataReadFallback`. The isolated proof command is
`queue-rs/polis-api/conformance/metadata-read-run.sh result.json`.

### Empty metadata choices

`GET`/`HEAD /api/v3/metadata/choices?conversation_id=...` stages empty results
behind `POLIS_API_METADATA_CHOICES_READS=1` and nginx route `metadataChoices`,
both off by default. Shared types are in `polis-contracts::metadata_choices`.
Required hybrid auth reuses verified participant membership scoped to the
conversation or an existing OIDC mapping. Unsupported auth/requests hand back.
Populated rows remain Node work because of cached conversation-ID enrichment;
this is not a complete route replacement. Inactive-only choices return `[]`.

`POLIS_API_METADATA_CHOICES_DATABASE_URL` configures independent primary auth/ID
and replica-capable read pools, each with one read-only connection, 15 ms acquire
and 50 ms statement limits under a 75 ms route deadline. No participation pool is
borrowed. `metadataChoicesServed`/`metadataChoicesFallback` count outcomes.
Run `queue-rs/polis-api/conformance/metadata-choices-run.sh result.json` for the
raw HTTP proof and regressions of earlier routes.

### Recently started conversations: empty results and developer refusals

`GET`/`HEAD /api/v3/conversations/recently_started` uses required hybrid auth and
Node's numeric `ADMIN_UIDS` allowlist. A verified user outside that list receives
the same 403 JSON. String IDs in the allowlist never confer numeric authority.
Missing/empty ADMIN_UIDS means no developers. Unsupported auth stays with Node.
Both `POLIS_API_RECENT_STARTED_READS=1` and nginx `recentStarted` default off.

The shared `polis-contracts::recent_started` contract covers canonical nonnegative
integer `sinceUnixTimestamp` seconds within JavaScript's exact millisecond range,
or the default last seven days, and empty arrays. The inclusive created boundary
matches Node. Populated SELECT * rows remain Node work until their complete schema
wire representation is staged; this is not a full route replacement.

Independent primary auth and replica-capable read pools use
`POLIS_API_RECENT_STARTED_DATABASE_URL`, with optional READ_ONLY_DATABASE_URL,
one read-only connection each, 15 ms acquire/50 ms statement limits and a 75 ms
route deadline. No participation pool is borrowed. Outcomes are counted by
`recentStartedServed`/`recentStartedFallback`. Run
`queue-rs/polis-api/conformance/recent-started-run.sh result.json` for raw proof.

### Recent conversation activity: empty results and developer refusals

`GET`/`HEAD /api/v3/conversations/recent_activity` uses required hybrid auth and
Node's numeric `ADMIN_UIDS` allowlist. A verified user outside that list receives
the same 403 JSON. String IDs in the allowlist never confer numeric authority.
Missing/empty ADMIN_UIDS means no developers. Unsupported auth stays with Node.
Both `POLIS_API_RECENT_ACTIVITY_READS=1` and nginx `recentActivity` default off.

The shared `polis-contracts::recent_activity` contract covers canonical nonnegative
integer `sinceUnixTimestamp` seconds within JavaScript's exact millisecond range,
or the default last seven days, and empty arrays. The inclusive modified boundary
matches Node. Populated SELECT * rows remain Node work until their complete schema
wire representation is staged; this is not a full route replacement.

Independent primary auth and replica-capable read pools use
`POLIS_API_RECENT_ACTIVITY_DATABASE_URL`, with optional READ_ONLY_DATABASE_URL,
one read-only connection each, 15 ms acquire/50 ms statement limits and a 75 ms
route deadline. No participation pool is borrowed. Outcomes are counted by
`recentActivityServed`/`recentActivityFallback`. Run
`queue-rs/polis-api/conformance/recent-activity-run.sh result.json` for raw proof.

### Tree-invitation waves: bounded moderator reads

`POLIS_API_TREEVITE_WAVES_READS=1` stages GET/HEAD `/api/v3/treevite/waves`.
The API and nginx `RUST_API_ROUTES=treeviteWaves` switches default off.
Set `POLIS_API_TREEVITE_WAVES_DATABASE_URL` for primary identity reads; the
separate data/authority pool uses `READ_ONLY_DATABASE_URL` when configured.
Each read-only pool has one connection, 15 ms acquisition and 50 ms statement
limits; the entire route has a 75 ms deadline. Participation pools are separate.

Existing scoped participant membership or verified OIDC mappings establish the
UID; the shared authority library applies Node's site-moderator predicate and
numeric `ADMIN_UIDS` bypass. Owners with NULL site IDs are denied, as in Node.
The exact 403, populated/empty arrays, bigint strings, nullable fields and
millisecond UTC dates are supported. Canonical optional integer `wave` filters
are accepted; more than 500 rows, unusual dates, cookies, creation-dependent
authentication and unsupported requests remain counted Node work. No writes.
`treeviteWavesServed` / `treeviteWavesFallback` expose the boundary. The generated
live replay covers roles, site changes, filters, compression and HTTP caching.

### Tree-invitation listing: bounded pagination

`POLIS_API_TREEVITE_INVITES_READS=1` and nginx `RUST_API_ROUTES=treeviteInvites`
stage GET/HEAD `/api/v3/treevite/invites`; both default off. Set
`POLIS_API_TREEVITE_INVITES_DATABASE_URL` for primary identity reads. The separate
read-only data/authority pool uses `READ_ONLY_DATABASE_URL` when configured.
Each pool has one connection, 15 ms acquisition and 50 ms statements; the whole
route has a 75 ms deadline. Participation resources remain separate.

Scoped hybrid identity and the shared site-moderator rule match the waves route.
Canonical integer wave_id/status filters and limit/offset match Node's defaults,
clamping and nonpositive handling. Only owner-controlled invites are returned.
At most 1,000 matching rows are admitted; equal creation timestamps, unusual
dates, count/read disagreement and unsupported authentication hand back to Node.
Unique descending ordering, bigint strings, nullable fields and pagination
metadata are preserved. `treeviteInvitesServed` / `treeviteInvitesFallback` count
the boundary; no database writes or authentication creation paths are added.

### Tree-invitation CSV: moderator refusals only

`POLIS_API_TREEVITE_CSV_READS=1` and nginx `RUST_API_ROUTES=treeviteCsv` stage
GET/HEAD `/api/v3/treevite/invites/csv`; both default off. Set
`POLIS_API_TREEVITE_CSV_DATABASE_URL` for primary identity reads. The independent
read-only authority pool uses `READ_ONLY_DATABASE_URL` when configured. Each
pool has one connection, 15 ms acquisition and 50 ms statements, with a 75 ms
whole-route deadline; participation pools are separate.

Only verified, conversation-scoped identities denied by the shared Node
site-moderator policy receive the matching 403. All authorized CSV downloads
remain counted Node work, including empty exports: filenames use Node's cached
conversation ID and dates depend on its local timezone. No CSV result or full
route replacement is claimed. Unsupported auth/requests and database failures
also hand back; no creation path or writes. `treeviteCsvServed` and
`treeviteCsvFallback` expose this boundary.

### Conversation preload: public presentation fields

`POLIS_API_CONVERSATION_PRELOAD_READS=1` and nginx
`RUST_API_ROUTES=conversationPreload` stage GET/HEAD
`/api/v3/conversations/preload`; both default off. Set
`POLIS_API_CONVERSATION_PRELOAD_DATABASE_URL` for a dedicated primary read-only
pool,matching Node's conversation-data read. It has one connection,15 ms
acquisition/50 ms statement limits and a75 ms configured whole-route timeout.
Participation pools are separate;no writes or identity creation are performed.

A single ASCII alphanumeric conversation_id up to300 bytes is admitted. The
public projection preserves nullable text and auth flags,bigint creation time
as a string,and the two fixed false auth-needed fields. Unknown/ambiguous IDs,
cookies,Authorization headers and unsupported requests remain counted Node
work. `conversationPreloadServed` / `conversationPreloadFallback` expose the
boundary;no full middleware or arbitrary-query replacement is claimed.

### Owner participation summaries: PID counts

`POLIS_API_PARTICIPATION_READS=1` and nginx `RUST_API_ROUTES=participationRead`
stage GET/HEAD `/api/v3/participation`; both default off. Set
`POLIS_API_PARTICIPATION_DATABASE_URL` for primary identity reads; the
separate read-only authority/count pool uses `READ_ONLY_DATABASE_URL` if set.
Each pool has one connection,15 ms acquisition/50 ms statement limits and a
75 ms configured whole-route timeout. Participation pools remain separate.

Verified scoped hybrid identity and the shared strict-owner policy establish
access; site moderators and configured admins have no independent bypass.
Without XID mappings,the response contains event counts keyed by PID,or the
matching409 when strict=true. Counts do not inspect vote values. XID summaries,
more than1000 PIDs,unsupported request/auth shapes and failures hand back to
Node. Canonical strict=true/false is accepted; no product writes or vote-value
changes. `participationReadServed` / `participationReadFallback` count the staged
boundary. No complete XID/report or voting endpoint replacement is claimed.

### Global conversation listings: empty developer results

`POLIS_API_ALL_CONVERSATIONS_READS=1` and nginx `RUST_API_ROUTES=allConversations`
stage GET/HEAD `/api/v3/all_conversations`; both default off. Set
`POLIS_API_ALL_CONVERSATIONS_DATABASE_URL` for primary hybrid identity reads.
The independent data pool uses `READ_ONLY_DATABASE_URL` when configured. Both
pools are read-only, one connection each, with 15 ms acquisition and 50 ms
statement limits; the configured route timeout is 75 ms. Participation pools
remain separate.

Verified hybrid identity and numeric `ADMIN_UIDS` preserve the developer gate.
Nondevelopers receive the matching403. Developer results are served only when
no conversation matches the optional ASCII owner_email filter; populated sets,
including empty pages of nonempty sets, remain Node work. Canonical limit and
offset preserve the default50, maximum500 and zero offset pagination metadata.
Other filters, unsupported shapes and failures hand back to Node. Counters
`allConversationsServed` and `allConversationsFallback` expose this boundary.
No product writes or complete populated-list replacement is claimed.

### Report listings: empty results and moderator refusals

`POLIS_API_REPORTS_READ_READS=1` and nginx `RUST_API_ROUTES=reportsRead` stage
GET/HEAD `/api/v3/reports`; both default off. Set
`POLIS_API_REPORTS_READ_DATABASE_URL` for the primary identity/report data pool.
A separate authority pool uses `READ_ONLY_DATABASE_URL` when configured. Each
read-only pool has one connection,15 ms acquisition/50 ms statement limits;
the configured route timeout is 75 ms. Participation pools remain separate.

Optional verified hybrid identity preserves anonymous no-filter empty results.
A conversation filter requires a verified scoped identity and the shared
moderator policy; refusals match403. Empty owned-report or authorized conversation
results are served. Populated rows,report_id capabilities,combined filters and
unsupported requests stay counted Node work. Authority connections are released
before primary report reads. No report writes or full report-result replacement.
Counters are `reportsReadServed` and `reportsReadFallback`.

### Bucket-to-participant mappings

`POLIS_API_BID_TO_PID_READS=1` and nginx `RUST_API_ROUTES=bidToPid` stage GET/HEAD
`/api/v3/bidToPid`; both default off. `POLIS_API_BID_TO_PID_DATABASE_URL` supplies
primary identity/code reads; a separate map pool uses `READ_ONLY_DATABASE_URL`
when configured. Each read-only pool has one connection,15 ms acquisition and
50 ms statement limits;the configured route timeout is75 ms. Existing
participation pools remain separate.

Optional hybrid credentials are verified and participant tokens scoped to the
conversation. Missing or stale mapping rows return the existing304; freshness
uses the embedded data.math_tick,including Node's zero/latest and absent-field
behavior. Table math_tick is not substituted. Typed nested integer PID arrays
retain order,up to1000 clusters/10000 entries/1MiB blob. Unsupported shapes,
credentials,queries and failures hand back to Node. No participant or math writes.
Counters `bidToPidServed` and `bidToPidFallback` expose the staged boundary.

### Conversation statistics: moderator refusals

`POLIS_API_CONVERSATION_STATS_READS=1` and nginx
`RUST_API_ROUTES=conversationStats` stage GET/HEAD `/api/v3/conversationStats`;
both default off. Set `POLIS_API_CONVERSATION_STATS_DATABASE_URL` for primary
identity/code reads;the independent authority pool uses `READ_ONLY_DATABASE_URL`
when configured. Both read-only pools have one connection,15 ms acquisition and
50 ms statement limits;the configured route deadline is75 ms. Participation
pools remain separate,and authorized statistics stay on Node's report/export pool.

Verified scoped hybrid identity and the shared moderator policy admit only exact
403 refusals. Authorized statistics,report_id capabilities,anonymous requests
and unsupported shapes stay counted Node work. Canonical safe-integer until is
accepted without changing the permission decision. This slice reads no event or
vote values and performs no product writes. Counters are
`conversationStatsServed` and `conversationStatsFallback`.

### Topic agenda selections: empty results

`POLIS_API_TOPIC_SELECTIONS_READS=1` and nginx `RUST_API_ROUTES=topicSelections`
stage GET/HEAD `/api/v3/topicAgenda/selections`;both default off. Set
`POLIS_API_TOPIC_SELECTIONS_DATABASE_URL` to primary for code,membership and
selection reads. Its dedicated read-only pool has one connection,15 ms
acquisition/50 ms statement limits and a75 ms configured route deadline.
Participation pools remain separate.

Cookieless anonymous requests receive the matching no-selections object.
With the existing participant verifier enabled,scoped anonymous/standard
participant tokens must resolve exact existing membership before an empty
selection set is served. Populated selections,OIDC identity/PID cache lookup,
XIDs,Treevite credentials and unsupported requests remain counted Node work.
This read path never allocates participants,mints credentials or writes selections.
Counters `topicSelectionsServed` and `topicSelectionsFallback` expose its boundary.

### Participant-owned invites: empty results

`POLIS_API_TREEVITE_MY_INVITES_READS=1` and nginx `RUST_API_ROUTES=treeviteMyInvites`
stage GET/HEAD `/api/v3/treevite/myInvites`;both default off. Set
`POLIS_API_TREEVITE_MY_INVITES_DATABASE_URL` for primary code/membership reads.
The separate invite pool uses `READ_ONLY_DATABASE_URL` when configured. Both
pools are read-only,size one,15 ms acquisition/50 ms statement limits,with a
75 ms configured route deadline. Participation pools remain separate.

Existing scoped anonymous/standard participant tokens must resolve exact
existing membership. Only empty pending-invite sets are served. Populated
credentials,OIDC/PID-cache lookups,XIDs,Treevite credentials or enabled
conversations,and unsupported requests remain counted Node work. This read
never allocates participants or invitations. Counters `treeviteMyInvitesServed`
and `treeviteMyInvitesFallback` expose this boundary.

### Public topic-prioritization availability

`POLIS_API_TOPIC_PRIORITIZE_READS=1` and nginx `RUST_API_ROUTES=topicPrioritize`
stage GET/HEAD `/api/v3/participation/topicPrioritize`;both default off. Set
`POLIS_API_TOPIC_PRIORITIZE_DATABASE_URL` to primary,matching Node's report read.
Its dedicated read-only pool has one connection,15 ms acquisition/50 ms statement
limits and a75 ms configured route deadline. Participation pools remain separate.

The response preserves the input conversation code,the newest report capability
and nullable BIGINT creation string,or the exact no-report object. As in Node,
has_delphi_data is optimistic and merely follows report presence;no Delphi data
query is performed. Equal newest created values (including NULL ties),ambiguous
codes,headers/queries outside the staged subset and read failures remain counted
Node work. No report or participant writes. Counters are `topicPrioritizeServed`
and `topicPrioritizeFallback`.

### Legacy conversation lists: empty matching sets

`POLIS_API_LEGACY_CONVERSATIONS_READS=1` and nginx `RUST_API_ROUTES=legacyConversations`
stage GET/HEAD `/api/v3/conversations`;both default off. Set
`POLIS_API_LEGACY_CONVERSATIONS_DATABASE_URL` for primary hybrid identity reads.
The separate data pool uses `READ_ONLY_DATABASE_URL` when configured. Each pool
is read-only,size one,with15 ms acquisition and50 ms statement limits;the
configured route deadline is75 ms. Participation pools remain separate.

Optional verified hybrid identity preserves the anonymous403. Signed-in empty
matching sets preserve direct owner,same-site and optional participant visibility,
plus canonical limit and active/draft booleans. There is no administrator bypass.
Populated sets,context and conversation-ID queries,unsupported auth and request
shapes remain counted Node work. Counters `legacyConversationsServed` and
`legacyConversationsFallback` expose the boundary. The separate owner cursor
contract is unchanged. No writes or complete populated-list replacement.

### Participant Treevite context: no wave or invites

`POLIS_API_TREEVITE_ME_READS=1` and nginx `RUST_API_ROUTES=treeviteMe` stage
GET/HEAD `/api/v3/treevite/me`;both default off. Set
`POLIS_API_TREEVITE_ME_DATABASE_URL` for primary code/membership reads.
The independent context pool uses `READ_ONLY_DATABASE_URL` when configured.
Both pools are read-only,size one,15 ms acquisition/50 ms statement limits,
with a75 ms configured route deadline. Participation pools remain separate.

Scoped anonymous/standard participant tokens must resolve exact existing
membership. Only the no-wave/no-owned-invites context is served,preserving
participant PID/ZID and null wave. Any joined wave or owned invitation remains
Node work. OIDC/PID-cache lookup,XIDs,Treevite credentials or enabled
conversations,and unsupported requests also hand back. No participant or
invitation allocation occurs. Counters `treeviteMeServed` and
`treeviteMeFallback` expose this boundary.

### Participant XID CSV downloads

`POLIS_API_XID_REPORT_READS=1` and nginx `RUST_API_ROUTES=xidReport` stage
GET/HEAD `/api/v3/xid/<uuid>-xid.csv`; both default off. Set
`POLIS_API_XID_REPORT_DATABASE_URL` to the primary identity database and
`READ_ONLY_DATABASE_URL` to Node's replica (defaults to the route database).
Separate read-only identity and replica pools each have one connection,
15 ms acquisition and 50 ms statement limits, under one 75 ms route deadline.
The identity connection is released before replica work. Participation pools
remain separate; no writes or external provider calls occur.

Required verified hybrid identity precedes a fresh canonical UUID lookup.
Only existing mapped OIDC accounts or verified existing participant identities
are admitted. Configure the existing static read JWKS/participant verifier;
missing, invalid and unsupported credentials hand back to Node. Possessing a
UUID alone never authorizes a download. A resolved UUID then uses Node's exact
site-moderator and numeric `ADMIN_UIDS` rule; a verified nonmoderator gets its
403 refusal before any XID query. Unknown UUIDs remain Node's 404. Owner status
alone does not bypass a NULL site id, matching Node's moderator predicate.

CSV keeps participant ordering, quoted XIDs, doubled quotes and final newline.
Empty exports are supported. Duplicate participant IDs, missing or ambiguous
UUIDs, more than 256 rows, XIDs over 4096 bytes or aggregate XID text over
32768 bytes, unsupported request shapes and read failures hand back to Node.
No forward/reverse CID cache is consulted for the UUID. Existing participant
identity resolution retains its separate membership checks.
Counters: `xidReportServed`, `xidReportFallback`.

### Existing email-invite reads

`POLIS_API_EINVITES_READ_READS=1` and nginx `RUST_API_ROUTES=einvitesRead` stage
GET/HEAD `/api/v3/einvites?einvite=<code>`; both default off. Set
`POLIS_API_EINVITES_READ_DATABASE_URL` to Node's primary database. Its separate
read-only pool has one slot, 15 ms acquisition, 50 ms statement limits and a
75 ms configured handler deadline; it never borrows participation connections.
This route performs no writes, minting, email delivery or external calls.

The code is the existing legacy capability. A single 1–100 character ASCII
alphanumeric/underscore/hyphen code admits an exact existing row. JSON preserves
column order, nullable email/created, and BIGINT created as a string. Unknown or
ambiguous codes, oversized email text, cookies/auth headers, bodies, duplicate
or unknown query keys and unsupported shapes hand back to Node and are counted.
Lookup is fresh on each request; there is no CID, PID or math cache dependency.
Counters: `einvitesReadServed`, `einvitesReadFallback`.

### Admin conversation HTML

`POLIS_API_ADMIN_PAGE_READS=1` and nginx `RUST_API_ROUTES=adminPage` opt into
GET/HEAD `/m/` paths beginning with a digit and another alphanumeric character.
Both switches default off. The fixed upstream comes from `STATIC_FILES_HOST`
and `STATIC_FILES_ADMIN_PORT` (or `STATIC_FILES_PORT`, default 8080).
The transport has four independent slots, no wait queue, a 75 ms whole-request
deadline, an 8 KiB response-header cap and a 16 KiB ASCII-document cap. It uses
no database, identity provider, participation pool or shared lock. DNS is resolved
once before listening, with a 75 ms startup bound; restart after an upstream
address change. Failed startup resolution leaves this route on Node while other
API routes remain available. There is no per-request resolver work. Only complete
200 responses with one Content-Length and no content/transfer encoding qualify.
GET bodies must arrive in one body-bearing read; fragmented bodies stay on Node.
Unsupported headers, authentication, query/body bytes, compression requests,
upstream failures and saturation hand back to Node before response emission.
The shared contract carries the request and rendered HTML. The renderer matches
the static stream's metadata replacement and retained suffix; this staged slice
is characterized against the small admin build, not arbitrary streamed content.


### Integration admin page

`POLIS_API_INTEGRATE_PAGE_READS=1` and nginx `RUST_API_ROUTES=integratePage`
opt into GET/HEAD paths beginning with `/integrate`, including suffixes without
an intervening slash, matching Express. Both switches default off. The route
uses the shared typed `integrate_page` contract and the fixed `/index_admin.html`
upstream. It applies the admin-page transport's existing ASCII, size, framing,
header and single-body-read limits. Identity, compression, query/body, unknown
headers, oversized or fragmented replies and upstream failures hand back to Node.

Its client has a separate four-slot semaphore, no queue, a 75ms request limit,
and startup-only bounded DNS. Failure affects only this client. It acquires no
database or participation connections. Neither static route enables the other.
`conformance/integrate-page-run.sh` proves raw Node byte equality and inherited
matrices; `nginx-routing.sh` checks routing and handoff. This browser page has no
CLI requests; the CLI differential makes no positive serving claim for it.


### Delphi report validation

`GET`/`HEAD /api/v3/delphi` is staged behind `POLIS_API_DELPHI_READS=1`
and nginx `RUST_API_ROUTES=delphiRead`, both off by default. Set
`POLIS_API_DELPHI_DATABASE_URL` to Node's read replica. Only missing/empty
report IDs (HTTP 400) and absent reports (HTTP 404) are served, using the shared
`polis-contracts::delphi_read` request/response types. Existing reports and
DynamoDB responses remain Node, as do identity, body, duplicate/structured
query, job-filter and unsupported report-ID shapes. Accepted nonempty IDs
are at most 100 ASCII alphanumeric, underscore or hyphen characters.
The uncached report lookup has its own one-slot read-only pool: 15 ms acquire,
50 ms statement and 75 ms caller deadline. It never borrows a participation
pool or holds a connection over a remote service call. Database errors and
contention hand back to Node; cancellation retains the slot until the query
finishes. `delphiReadServed` and `delphiReadFallback` count the outcomes.
Run `queue-rs/polis-api/conformance/delphi-read-run.sh result.json` for raw
Node/Rust byte replay on the generated fixture stack. This slice does not
serve topics or claim DynamoDB/provider parity.


### Delphi narrative report validation

`GET`/`HEAD /api/v3/delphi/reports` is staged behind `POLIS_API_DELPHI_REPORTS_READS=1`
and nginx `RUST_API_ROUTES=delphiReports`, both off by default. Set
`POLIS_API_DELPHI_REPORTS_DATABASE_URL` to Node's read replica for validation-only
mode. Without `DELPHI_RESULT_BACKEND=postgres`, only missing/empty
report IDs and absent reports (both HTTP 200, matching Node) are served, using the shared
`polis-contracts::delphi_reports` request/response types. Existing reports and
DynamoDB responses remain Node, as do identity, body, duplicate/structured
query, section/topic/job-filter and unsupported report-ID shapes. Accepted nonempty IDs
are at most 100 ASCII alphanumeric, underscore or hyphen characters.
The uncached report lookup has its own one-slot read-only pool: 15 ms acquire,
50 ms statement and 75 ms caller deadline. It never borrows a participation
pool or holds a connection over a remote service call. Database errors and
contention hand back to Node; cancellation retains the slot until the query
finishes. `delphiReportsServed` and `delphiReportsFallback` count the outcomes.
Run `queue-rs/polis-api/conformance/delphi-reports-run.sh result.json` for raw
Node/Rust byte replay on the generated fixture stack. This slice does not
serve narrative reports or claim DynamoDB/provider parity. PostgreSQL mode
extends this route as described in “PostgreSQL narrative reports” below.


### Delphi visualization jobs

`GET`/`HEAD /api/v3/delphi/visualizations` remains behind
`POLIS_API_DELPHI_VISUALIZATIONS_READS=1` and nginx
`RUST_API_ROUTES=delphiVisualizations`, both off by default. The existing
`POLIS_API_DELPHI_VISUALIZATIONS_DATABASE_URL` pool resolves reports (one slot,
15 ms acquire, 50 ms statement). Without the Postgres result backend, only
missing/unknown report validation is served and its 75 ms deadline is unchanged;
existing reports, credentials and S3 work stay with Node.

With `DELPHI_RESULT_BACKEND=postgres`, set `DELPHI_RESULT_ENV`, the same optional
`DELPHI_RESULT_SCOPE` as Node, and the primary
`POLIS_API_DELPHI_VISUALIZATIONS_RESULTS_DATABASE_URL`. Its independent read-only
pool has two slots, 15 ms acquisition and 200 ms statement bounds. It reads the
existing job views/controls and the same native graph/attempt/provider liveness
relations as Node; use the existing Node read login's access, without new grants.
The whole metadata request is bounded at 750 ms; nginx waits up to 1 second.
No participation connection or lock is shared.

The public response keeps `status`, `report_id`, `visualizations: []` and Node's
job fields/order. Native rows hide archived copies, current native liveness is
read separately after the result snapshot, and `job_id` filters the completed
metadata list. This does not invent a static visualization artifact contract.
The first result snapshot must fit a conservative single-page bound (512 KiB,
1,000 jobs); larger listings, unsupported legacy coercions and unavailable reads
hand back to Node, without a partial list, and so does a liveness sweep that
cannot finish within these bounds. `delphiVisualizationsServed` and
`delphiVisualizationsFallback` count outcomes.

`queue-rs/polis-api/conformance/delphi-visualizations-pg-run.sh result.json`
replays the unchanged Postgres baseline and compares native jobs, filters and
terminal liveness. Set unique `COMPOSE_PROJECT_NAME`, `POLIS_RECOVERY_PG_PORT`,
and the local `DELPHI_VISUALIZATIONS_PG_NODE_IMAGE`,
`DELPHI_VISUALIZATIONS_PG_POSTGRES_IMAGE`, and
`DELPHI_VISUALIZATIONS_PG_API_IMAGE` (fixture-clock) images. The shared CLI
DynamoDB differential still proves existing-report handoffs; the dedicated
Postgres run provides serving proof. No Node handler, schema, writer or
production switch changes.

### Topic statistics validation

`GET`/`HEAD /api/v3/topicStats` is staged behind `POLIS_API_TOPIC_STATS_READS=1`
and nginx `RUST_API_ROUTES=topicStats`, both off by default. Set
`POLIS_API_TOPIC_STATS_DATABASE_URL` to Node's read replica. Only missing/empty
report IDs (HTTP 400) and absent reports (HTTP 404) are served, using the shared
`polis-contracts::topic_stats` request/response types. Existing reports and
DynamoDB/Postgres results remain Node, as do identity, body, duplicate/structured
query, extra filters and unsupported report-ID shapes. Accepted nonempty IDs
are at most 100 ASCII alphanumeric, underscore or hyphen characters.
The uncached report lookup has its own one-slot read-only pool: 15 ms acquire,
50 ms statement and 75 ms caller deadline. It never borrows a participation
pool or holds a connection over a remote service call. Database errors and
contention hand back to Node; cancellation retains the slot until the query
finishes. `topicStatsServed` and `topicStatsFallback` count the outcomes.
Run `queue-rs/polis-api/conformance/topic-stats-run.sh result.json` for raw
Node/Rust byte replay on the generated fixture stack. This slice does not
serve topic statistics or claim DynamoDB/Postgres/provider parity.


### Collective statement validation

`GET`/`HEAD /api/v3/collectiveStatement` is staged behind `POLIS_API_COLLECTIVE_STATEMENT_READS=1`
and nginx `RUST_API_ROUTES=collectiveStatement`, both off by default. Set
`POLIS_API_COLLECTIVE_STATEMENT_DATABASE_URL` to Node's read replica. Only missing/empty
report IDs with no statement ID (HTTP 400), and absent reports (HTTP 404), are served, using the shared
`polis-contracts::collective_statement` request/response types. Existing reports and
DynamoDB responses remain Node, as do identity, body, duplicate/structured
query, any statement ID parameter, job-filter and unsupported report-ID shapes. Accepted nonempty IDs
are at most 100 ASCII alphanumeric, underscore or hyphen characters.
The uncached report lookup has its own one-slot read-only pool: 15 ms acquire,
50 ms statement and 75 ms caller deadline. It never borrows a participation
pool or holds a connection over a remote service call. Database errors and
contention hand back to Node; cancellation retains the slot until the query
finishes. `collectiveStatementServed` and `collectiveStatementFallback` count the outcomes.
Run `queue-rs/polis-api/conformance/collective-statement-run.sh result.json` for raw
Node/Rust byte replay on the generated fixture stack. This slice does not
serve collective statements or claim DynamoDB/provider parity.


### Disabled operations identity

`POLIS_API_OPS_WHOAMI_READS=1` and nginx `RUST_API_ROUTES=opsWhoami`
stage GET/HEAD `/api/v3/ops/whoami`. Both switches default off. Serving also
requires `OPS_ENABLED=false` explicitly on the Rust process, matching Node.
Keep that setting synchronized with Node; missing, enabled or other values
hand every request back. The slice returns the existing disabled-policy 404
JSON and private/no-store, Vary: Authorization and nosniff headers.
Enabled operations, authenticated/cookie requests, bodies and nonempty query
strings stay counted Node handoffs. No OIDC verification, policy evaluation,
page registry, database, pool, cache or provider is consulted in Rust.
The shared contract is in `polis-contracts/src/ops_whoami.rs`.


### Disabled operations pages

`POLIS_API_OPS_PAGE_READS=1` and nginx `RUST_API_ROUTES=opsPage` stage
GET/HEAD `/api/v3/ops/page/:id` disabled-policy 404 responses. Both default off.
Rust requires literal `OPS_ENABLED=false`, kept synchronized with Node.
Only nonempty ASCII alphanumeric, underscore or hyphen IDs of at most 128 bytes
are admitted. Other IDs, identity/cookies, bodies, queries and methods hand back.
The Node private/no-store, Vary and nosniff envelope is preserved. Enabled ops
and page/provider/registry evaluation remain Node. No DB or participation
resources are acquired. The shared contract is `polis-contracts/src/ops_page.rs`.


### Operations catch-all

`POLIS_API_OPS_CATCHALL_READS=1` and nginx `RUST_API_ROUTES=opsCatchall`
stage unmatched GET/HEAD `/api/v3/ops` and `/api/v3/ops/...` 404 responses.
Both default off and require literal `OPS_ENABLED=false` synchronized with Node.
The registered `whoami` and `page` path families keep their independent switches.
Only ASCII alphanumeric, underscore or hyphen path segments within 256 total
bytes are admitted, plus the root with or without its slash. Other encodings,
identity/cookies, bodies, queries and methods stay Node. No database, provider
or participation resources are acquired. The no-store response uses the shared
contract in `polis-contracts/src/ops_catchall.rs`.


### Delphi run record

`GET`/`HEAD /api/v3/delphi/run?job_id=<uuid>` serves one Delphi job's run
record, the `delphi-run/1` contract (`polis-contracts/src/delphi_run.rs`),
behind `POLIS_API_DELPHI_RUN_READS=1` and nginx `RUST_API_ROUTES=delphiRun`,
both off by default. It is a Rust-only route: Node has no handler for the
path, so every hand-back (polis-api's 502, no answer within nginx's 3 s, a
request shape the route does not model) reaches Node's 404.

- **The read.** One call to `pd_run_record(env, job)` (migration 000041), a
  SQL function that reads the job, its last attempt, its graph position, the
  finalized manifest, its provider requests and every family of its published
  bundle in one statement, so the record is one snapshot.
  `POLIS_API_DELPHI_RUN_DATABASE_URL` names a login in
  `polis_queue_executor`, the function's only grantee; `DELPHI_RESULT_ENV` is
  the queue env, as for Node. Its own pool: 2 slots, 50 ms acquire, 2 s
  statement timeout. The whole request has 2.5 s.
- **Who may read it.** Node's rule for `GET /api/v3/delphi/logs`
  (`hybridAuth`, then `isModerator(zid, uid)` for the job's conversation: a
  moderator of the owner's site, or an administrator in `ADMIN_UIDS`), with
  Node's refusal shapes: no `Authorization: Bearer` header, 401
  `{"error":"No authentication token found"}` before any read; no job id, 400
  `job_id is required`; no such job (or not a lowercase uuid), 404
  `Job not found`; not a moderator, 403 `polis_err_delphi_run_auth`. Identity
  comes only from a token polis-api verifies (polis-auth's participant
  verifier, or OIDC through `POLIS_API_READ_JWKS_FILE`); any other token (an
  XID token, an unknown subject, a bad signature) hands back. Identity, the
  moderator rule and the conversation's zinvite are read on a second pool,
  `POLIS_API_DELPHI_RUN_AUTH_DATABASE_URL`, else Node's
  `READ_ONLY_DATABASE_URL`, else `DATABASE_URL`: 1 slot, 50 ms acquire,
  100 ms statement timeout. Neither pool is a participation pool, and no
  connection is held across another call.
- **Recorded, and not yet recorded.** From the function: identity, report,
  kind, origin, stage, state, the last attempt (number, lease epoch, outcome,
  started and ended, exit proof), graph id, root and, on a root, the other
  nodes; configuration, code version, the finalized manifest's inputs, its
  embedding, topic-name and narrative models, its clustering model and seed
  (on a run whose manifest names them) and token counts; provider
  requests; pinned; and for each family of the job's published bundle its
  producing run, the run each upstream family came from, its batch (content
  sha256, row count) and its publication (scope and generation; `succeeded`
  while the served pointer still resolves it, else `superseded`). Recorded
  nowhere yet, so always `null`: `math_snapshot`, the statement model,
  prompt versions and `label`. A failure is given
  only when the job was cancelled or its recorded code (before any `:`
  detail) is one of the contract's closed codes; its stage is `null`. A job
  that published nothing lists no family. A full pipeline run still writes
  empty copies of the seven retired math families (clearing the import's);
  the contract has no new run produce a legacy family, so those empty copies
  are left out, and a non-empty one is refused. A record the contract
  refuses is not served (hand-back).
- **Byte stability.** The body is `wire::to_json` of the record.
  `conformance/delphi-run-fixtures/` holds the function's output and the
  route's bytes for a real local sequence (a full pipeline run, a
  collective-statement save over its topics, a second full pipeline run),
  read after all three finished; and, from a later recording of the same
  sequence carried one step further and read after all four finished, for a
  second collective-statement save after the second run
  (`statement-after-second`). That save rewrites the statement family whole,
  so its record names one job for a family that holds a statement over each
  run's topics; `statement-after-second.rows.json` holds what the record
  does not: the four job ids of that recording and the stored rows of the
  statements and of the topic names published beside them.
  A unit test rebuilds each record and compares the bytes. The db-tests
  check the rule, the refusals and pool isolation. Run
  `queue-rs/polis-api/conformance/delphi-run-run.sh result.json` for real
  runs through polis-jobs and every answer recorded and checked against the
  function; with `DELPHI_RUN_FIXTURES=<directory>` it also writes each
  job's files under the fixture names. `delphiRunServed` and
  `delphiRunFallback` count the outcomes.

### Typed Delphi assignments (off by default)

`GET` and `HEAD /api/v3/delphi/runs/:job_id?families=assignments` serve the
existing `delphi-job-result/1` envelope for a moderator of the job's conversation,
using the same verified identity and moderator rule as `/api/v3/delphi/run`.
This first slice requires exactly `families=assignments`; other selectors,
repeats, bodies and unsupported methods hand back to Node. Node has no handler
for this new route, so a hand-back becomes its 404. Missing bearer tokens return
401; unknown or noncanonical job UUIDs return 404; non-moderators return 403.

Both switches default off: `POLIS_API_DELPHI_RESULT_READS=1` in polis-api and
`RUST_API_ROUTES=delphiResult` in nginx are required. The independent result pool
uses `POLIS_API_DELPHI_RESULT_DATABASE_URL` (an executor-member login), two slots,
a 50 ms acquisition timeout and a 2 s statement timeout. Its auth pool uses
`POLIS_API_DELPHI_RESULT_AUTH_DATABASE_URL`, then `READ_ONLY_DATABASE_URL`, then
`DATABASE_URL`, with one slot, 50 ms acquisition and 100 ms statements.
`DELPHI_RESULT_ENV` is required. All transactions are read-only; the whole request
is bounded at 2.5 s. Neither pool shares participation slots. The executor login
has other capabilities: the existing read-replica/enablement requirement for
Delphi reads still applies; this route does not enable itself.

The route calls `pd_run_record(env, job)` and then
`pd_result_artifact_family(env, artifact_id, family)` with the resolved immutable
artifact, never the current publication pointer. Row counts are checked; input
and output documents are limited to 8 MiB and assignments to 100,000 comments.
Malformed consumed tagged values, duplicate comment ids, noncanonical layers or
unrepresentable contract states hand back, with no coercion or invented model.
Ready results require a recorded topic model and completion timestamp; queued
jobs with no attempt return pending, active attempts running, and terminal
failures only when their recorded failure maps to the contract's closed codes.
Retry-wait/parked states and completed imports or synchronous saves without the
required model manifest currently hand back. Unavailable families are omitted;
an explicitly empty produced assignments family is an empty map.

The top-level job/run ids always name the requested job. For each family's actual
producer job/run/batch/digest, use `/api/v3/delphi/run?job_id=...` as the provenance
companion. Inherited assignments keep their original producer there; this route
adds no fields to either contract. Counts not recorded by the job remain null,
and neither live math nor current model defaults are substituted.

`conformance/delphi-result-run.sh` runs two real local pipelines with a generated
local sign-in and a sign-aware public fixture. Its raw replay compares the first
job's body before and after the second publication, constructs expected bytes
from immutable SQL rows, validates both client schemas and tests authentication,
HEAD, unsupported selectors and served/fallback counters. It uses the same
`DELPHI_RUN_*` settings as `delphi-run-run.sh`; `DELPHI_RUN_CODE_VERSION` may supply
the source revision for an archive tree. The worker uses no paid model provider.

The producer reserves nullable slots for hierarchy layers it did not compute.
A stored `{"NULL":true}` layer slot is absent from that comment's assignments;
it is never converted to a cluster id. The explicit unassigned-cluster value
still uses the contract's `Cluster::Unassigned` encoding.

### Report topic map (off by default)

`GET` and `HEAD /api/v3/delphi/topicMap?report_id=…[&job_id=…][&source=served|shadow][&selection=…]`
answer a run's topic map, the document `polis-topic-map/1`, as the run stored
it. A run that makes a map stores it in the result family
`Delphi_TopicMapDocument` (key `conversation_id`, `part`; migration 000049
and `polis-topic-map/src/stored.rs`), in its own result batch: the document
(`document`, attribute `body`, `S`), its gzip (`document.gz`, `body`, `B`) and
its SHA-256 (`sha256`, `body`, `S`, 64 lowercase hex digits); or, with nothing
to draw, one row `no_map` whose `reason` (`S`) is `too_large`,
`no_positions`, `no_topics` or `too_few_comments`. Every row names the job
that stored it (`job_id`). The route sends the stored
gzip to a client that takes gzip and the stored document otherwise, with the
stored SHA-256 as a weak ETag (`If-None-Match` with it is 304, and then no
part crosses the database connection). It never builds, hashes, compresses or
parses a map. A Rust-only route: Node has no handler for this path, so a
hand-back becomes its 404. Its contract is
`polis-contracts/src/delphi_topic_map.rs`.

Which run: without `job_id`, the run the conversation's results are served
from (`delphi_result_publications`) in the publication scope of the comment
rule asked for: `selection=participant_visible` (the default) reads the
deployment's scope (`DELPHI_RESULT_SCOPE`, else `delphi`), `all_comments` and
`all_but_moderated_out` read `<scope>:all_comments` and
`<scope>:all_but_moderated_out`. The scope is always named, so two rules' runs
are never read as one. `source=served` reads the served env
(`DELPHI_RESULT_ENV`); `source=shadow` reads the same way in the env named by
`POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV` (a `shadow-` env other than
`DELPHI_RESULT_ENV`; unset, `source=shadow` is 404
`polis_err_topic_map_no_source`). Without `source`, the served env is read
first; when it has nothing stored for the query (no served run in the scope,
a run whose own batch holds no map, or no such job), the shadow env is read
the same way on the same connection, and when the shadow has nothing stored
either, the served env's answer is given. Anything a run stored itself (a
map, a stored no-map reason, `too_large`, rows that are not a map) is that
side's answer. With no shadow env named, a query without `source` reads the
served env alone. `job_id` names one stored run
(`delphi_result_jobs`), which must be the report's conversation's and
finished, whichever comment rule it ran under. The map is read from the run's own batch only: the published
artifact for a served run, and for a named run the artifact its run record
(`pd_run_record`) gives for a family the run itself produced. Reads that walk
a publication's earlier batches would find an earlier run's map for a run
that stored none; this route never follows them, and every row it reads must
name the run's job (else it hands back). A run whose own batch holds no map
answers `not_stored`. A map is one run's: its parts come from one stored
family of one batch.
The answer says which run it is: `X-Polis-Topic-Map-Job` (the job that stored
the map), `X-Polis-Topic-Map-Source`, `X-Polis-Topic-Map-Scope` and
`X-Polis-Topic-Map-Selection` (the run's comment rule as its configuration
names it); the document's own `provenance`, when the step writes one, says
how it was made.

Who: anyone who holds the report id, for every query (any `selection`, any
`job_id` of the conversation, either `source`), as for the report's other
Delphi reads (`/api/v3/delphi`, `/delphi/reports`, `/delphi/visualizations`,
which Node registers without sign-in). What they receive depends on who they
are and on the comments' moderation at the time of the read, not of the run:

- A moderator of the conversation or a site administrator (a bearer token
  that verifies, then the moderation list's rule: the owner, a user of the
  owner's site, `ADMIN_UIDS`) receives the map as stored, with
  `Cache-Control: private, no-store` and `Vary: Authorization,
  Accept-Encoding`.
- Every other reader, a token that does not verify included, receives each
  comment held back now as a bare point: moderated out (`mod = -1`), inactive
  (`active = false`) or muted (`velocity <= 0`), the states Node's
  participant list leaves out. A comment not yet moderated (`mod = 0`, under
  strict moderation too) is not held back: a job that laid it out may show it
  (the map carries no comment text; a page gets text from Node's list, which
  gives none for such a comment). The report's `mod_level` is not applied: the
  job chooses the comments. The points that are not held back come first, as
  stored, then the bare points, ordered by position, each with its position
  only (`id` null, `topic` -1 at every level); `points.moderatedOut` is their
  count. A topic with no visible member is not sent. A topic with a held-back
  member, at any level, is sent with the generator's neutral name
  (`Topic <cluster>`), its label at the mean of its visible members and its
  count and weight over them; a topic with none keeps its name, place, count
  and weight. Parents are counted again over the visible members, and every
  label's colours (and each level's `cmapPalette`) are chosen again by the
  generator's palette from the points and labels sent, since the stored
  colours were chosen over every label, a dropped or moved one included. A
  map that holds no held-back comment is the stored bytes. These answers are
  `Cache-Control: no-cache` and `Vary: Accept-Encoding`.
- The held-back ids are read on the route's own read pool, on the connection
  that reads the map, before it (`SELECT array_agg(tid) FROM comments WHERE
  zid=$1 AND (mod=-1 OR active IS NOT TRUE OR velocity<=0)`, on the comments'
  `(zid)` index), once per request: a moderation committed while a request is
  under way reaches the next one, and a copy a client already has cannot be
  recalled. While the conversation has any, a reader's ETag is the SHA-256 of
  the stored digest, the form's name (`held-back/2`) and HMAC-SHA256 of the
  conversation and the ids under a 32-byte key each process draws at start and
  never writes down. This prevents offline enumeration of held-back ids. Tags
  still reveal changes in the held-back set within a process, and distinguish
  an empty set from a nonempty one when the stored digest is known. The
  statement computes the same, so `If-None-Match` still answers 304
  with no part crossing the connection; a moderator's ETag never answers 304
  to a reader while anything is held back, and a held-back set change is a new
  ETag from the next read. The two web boxes, and a process after a deploy,
  hold different keys: a client that meets another process re-downloads the
  map on an exact-tag mismatch. `If-None-Match: *` still answers 304 for an
  existing map, without comparing representations. With nothing held
  back, the reader's ETag is the stored digest, the moderators' too, and a
  304 for it is correct (the bytes are the same). The reader's form is made
  off the runtime's threads while the request keeps its place (in a release
  build, about 15 ms for a 9,000-comment map of 440 topics: inflate, rewrite,
  colours, deflate). The form and its gzip are kept per stored map and
  held-back set (the key is the stored digest and the keyed digest of the
  set), at most 64 forms and 32 MiB in the process, least recently used out
  first; a moderator's map is never one of them, and a held-back set that
  changes is another key, so a kept form is the form for the moderation the
  request read (a moderation change committed while a request is in flight
  may still miss that request). The held-back set is still read on every
  request. A form not yet kept is made once however many ask for it at
  once, at most one at a time in the process, and within a budget of 100 ms
  of rewriting per second (200 ms banked at most). Each rewrite is charged
  its estimated time before it starts (the slowest rate per stored byte the
  process has seen, with half again as headroom; before the first, the whole
  burst for a part at the stored-row bound) and settled with what it took
  when it ends, so rewrites arriving together cannot start on the same
  credit. The estimate is charged in full: a rewrite estimated above the
  200 ms bank starts only from a full bank and leaves the budget owing the
  rest, which the next rewrite waits to see repaid. So from any moment, the
  rewrite time spent `t` seconds later is at most 200 ms or the costliest
  single estimate, whichever is more, plus `t` tenths of a second, plus what
  rewrites took beyond their estimates. A rewrite is not interrupted: one slower than its
  estimate runs to its end and the next waits until the difference is
  repaid. The budget is wall time of the rewrite, not a reservation of CPU,
  and it covers making the form, not the rest of the request. Measured in
  a release build under the service's half CPU (arm64), a form takes about
  10 ms for a one-level map of 30,000 comments with 2,000 held back, and
  about 18 to 24 ms for a four-level map (300, 100, 30 and 10 topics, every
  level kept) of 4,000 comments with 1,500 held back; under the flood the
  rewrites stayed within the budget, beyond their charges by 0.05 to 0.07 s
  over about four seconds. A larger four-level map costs more per form and
  was not measured with every level kept. A request
  that cannot start one within the route's deadline is answered 503 with
  `Retry-After`, as the route sheds any other. A conversation that
  holds back more than 25,000 comments gives a reader no map (422
  `too_large`); a moderator still receives it.
- The route's database login must be able to `SELECT` on `comments`
  (`zid`, `tid`, `mod`, `active`, `velocity`). Without it the route answers
  500 `polis_err_topic_map_unreadable`, naming nothing, and sends no map.

A past run's map may later be removed to save storage, and then answers
`not_stored`, as a run that never stored one does.

Refusals as the neighbours': no `report_id` is 400; a report that does not
exist or has no conversation is 404 `Could not find conversation for
report_id`; a `job_id` that is not a canonical job id, names no run, or names
another conversation's run is 404 `Job not found`; an unknown `source` or
`selection`, or a `selection` with a `job_id`, is 400
`polis_err_topic_map_parameter` naming the key. With nothing to draw: 200
`{"status":"success",…,"job_id":…,"source":…,"scope":…,"reason":…}` with one
of `no_run`, `run_not_ready`, `not_stored` (a run from before runs stored
maps), `no_positions`, `no_topics` or `too_few_comments`. A stored `too_large`,
a part longer than a stored row (1 MiB) or a family longer than 4 MiB is 422
`polis_err_topic_map_too_large`, never a truncated map. Stored rows that are not a map the
route can serve (an unknown reason, a missing part, a row naming another job,
a digest that is not the document's, a gzip that is not the document) are 500
`polis_err_topic_map_unreadable`, whatever `If-None-Match` says. Before a
stored family is first sent, the process checks it once, off the runtime's
threads and after its connection has gone back: the document's SHA-256 must be
the stored digest and the gzip must inflate to exactly the document
(`miniz_oxide`). The verdict, never the bytes, is kept for the family (which
never changes), so later requests send one part with no check.

`GET /api/v3/delphi/topicMap?report_id=…&list=jobs` (with `source` and
`selection` as above, to narrow it) answers which runs of the report's
conversation a page can offer, so it can then read one by its `job_id`: 200
with `{"report_id":…,"jobs":[…]}`, the conversation's finished full pipeline
runs (`job_type` `full_pipeline`, status `COMPLETED`) of both sides together,
newest first by `created_at` then `job_id`, at most 50 (`MAX_LISTED`; an older
run is not listed and is still read by its `job_id`). Each entry is `job_id`,
`source` (`served` or `shadow`), `selection` (the rule its configuration
names, without its version; null if none this route knows), `created_at`
(RFC 3339, UTC), `points`, `levels`, `names` and `current`. They come from the
jobs' rows only (`delphi_result_jobs`), never from a map and never from a run
record per run: whether a run stored a map, how many points it laid out and
whether it stored topic names are in its run record only (`pd_run_record`,
one call per run), so a listed run may have stored no map (reading it gives
the no-map answer), and `points` is always null. `levels` is always null,
because topics per level are in the map's body only (read the map for them).
`names` is `{"by":"keywords","model":null}` for every run: a run's
configuration says only what naming was asked for, and a run that asked for a
model can still have stored the keyword fallback (no key, over its cap, a
failed call), so the configuration is not read; model-named runs will be
reported once the naming outcome (the manifest's `models.topic`) is readable
in the list's one statement (`none` is never said). `current` marks the
run a read with the same `report_id`, `source` and `selection` and no
`job_id` answers (per side in order, the served pointer's run when its record
holds that run's map at the pointer's artifact). The list is the same for
every reader, reads no comment and no identity, so moderating a comment never
changes it and it shows nothing of a held-back comment. It takes one of the
route's places and its pool like a map read (so a flood of lists is shed with
the same 503), in two statements: the jobs by the `(env, zid::text)` index
(`delphi_jobs_env_zid_text`; no index serves the order, since the view
exposes `created_at` as text, so each of the conversation's job rows on the
sides is read once and the newest 50 kept by a top-N sort, under the pool's
statement timeout), and the sides' served pointers (at most two rows) with
their runs' records (at most two `pd_run_record` calls, whatever the number
of runs). `list` with `job_id` is 400 `parameter: list`, as is a `list` other
than `jobs` (as an unknown `source` is).

Both switches default off: `POLIS_API_DELPHI_TOPIC_MAP_READS=1` in polis-api
(with `DELPHI_RESULT_BACKEND=postgres` and `DELPHI_RESULT_ENV`) and
`RUST_API_ROUTES=delphiTopicMap` in nginx. Its own read-only pool uses
`POLIS_API_DELPHI_TOPIC_MAP_DATABASE_URL` (a login that reads `reports` and
`comments` and is a member of `polis_queue_executor`), two slots, a 50 ms
acquisition timeout and a 2 s statement timeout. A request with a bearer token
reads who it is on a one-slot identity pool
(`POLIS_API_DELPHI_TOPIC_MAP_AUTH_DATABASE_URL`, else `READ_ONLY_DATABASE_URL`,
else `DATABASE_URL`; 50 ms acquisition, 100 ms statements); the identity
database not answering is 503. It has no other pool.

The participation path shares nothing with this route. Before anything is
read a request takes one of four places in the process; with none free it is
answered 503 `polis_err_topic_map_busy` with `Retry-After: 1` at once. A
request that finds no connection within 50 ms, or is not answered within its
3 s deadline, or whose statement times out or whose connection fails, is
answered the same 503: the route shedding its own load, never an answer about
the conversation; nginx passes it to the client. The stored
part crosses the connection only when it is within its bound, checked in the
statement. A place and its byte count are held until the answer has been
written to its connection, or the connection has dropped, or its write has
taken `HELD_WRITE_DEADLINE` (5 s, after which the connection is closed;
`http::hold_until_written`), and until its read has ended even when the
request has given up: so the stored bytes in the process, on their way to
clients included, are at most four parts (eight during a family's one check).
nginx buffers the answer in memory, so a slow reader normally holds nginx's
buffers, not polis-api's. The isolation tests are
`connection_bounds_topic_map_flood_leaves_participation_clear`,
`connection_bounds_warm_topic_map_answers_leave_participation_clear`,
`connection_bounds_held_topic_map_answers_keep_their_places_until_written`
(answers held open on the real HTTP server) and the load test
`connection_bounds_topic_map_saturation_keeps_participation_latency`.
`delphiTopicMapServed`, `delphiTopicMapFallback` and `delphiTopicMap` (places
in use now and at most, requests shed, maps sent and answered 304, stored
bytes held now and at most, families checked, and readers' forms: `rewrites`
made, `maxRewriting` at most at once, `formsReused`, `formsKept` and
`formBytesKept`) are on `/health`, switched on or off. The deploy's validation
reads none of them; it reads named fields only (`status`, `mathEnv`,
`routing`, `pools.common`, `postVotes`, `version`, `commit`).

### Topic report (off by default)

`GET` and `HEAD /api/v3/delphi/topicReport?report_id=…` answer the topic
report of the report's conversation: one `polis-topic-report/1` document, its
numbers and its texts (`polis-contracts/src/topic_report`, and the README
there). With nothing stored the answer is 200 with `reason: not_stored` and no
`schema`. The answers are `polis-contracts/src/delphi_topic_report.rs`. A
Rust-only route: Node has no handler for this path, so a hand-back is its 404.

The jobs store the numbers and each text by itself, and the route puts them
together. Each stored document is checked whole and gets the texts that name it
and hold; one that does not hold is left out and logged
(`delphi_topic_report_left_out`, with the conversation, the job and the
document, and never words). The default is the newest complete numbers by capture
time, with only texts bound to that numbers digest. Missing text never keeps an
older capture in front, and a delayed older completion never replaces newer
numbers. Equal capture times retain stored order.

The response adds `version` (the immutable numbers digest), `versions` (a bounded
list of `{numbers_sha256, read_at_ms}` dated captures, newest first), and
`freshness` alongside the document fields. `?version=<numbers digest>` reads that
capture with its matching text and current visibility filtering; an unavailable
version is 404 `polis_err_topic_report_version_not_found`, never the latest
capture. The storage reader includes a requested older capture even outside the recent
list, within the existing document/byte bounds. `madeOfOlder` counts forms explicitly
made from a historical capture.

Freshness says `fresh` when both raw-count deltas are zero, or `stale` when
either is positive, with `captured_at_ms`, `new_votes`, and `new_comments`.
One statement counts all vote rows and all submitted comments for the conversation
once each on the report pool, capped by its statement timeout and remaining
request deadline. Revotes, passes, importance rows and held-back comments count;
creation timestamps and latest-answer totals are not submission boundaries.
Counts are compared with `inputs.freshness` in the numbers job's captured atom.
The storage reader binds each atom to its producing job and numbers output and
includes it in the bounded read. Reports without a baseline say `unknown` with
`reason: capture_boundary_unavailable`. Failed counts produce `unknown` with
`reason: observation_unavailable`; counts below the captured baseline, or an
observation dated before capture, produce `unknown` with
`reason: observation_incomparable`. These optional observation failures preserve
the stored report and its current visibility filtering, without invented zeroes.
Every freshness form includes `checked_at_ms`: the database statement time for
successful observations, or the API clock when an observation fails or missing
capture metadata is assessed. Identical observations may reuse that actual time
within its clock minute; recovery changes cache matching and the ETag.
The count transaction has one absolute transport deadline covering setup,
counting, commit and rollback, with 500 ms reserved from the overall request
budget for the saved response. Required report/visibility failures and exhausted
whole-request deadlines still refuse the request. Deltas assume stored history
has not been removed and replaced; raw totals cannot detect that replacement.
Freshness is outside the numbers digest, inside the response ETag, and part of
cache matching. No schema or participation-path change is made.

Comments participants are not shown now (inactive, muted, moderated out, or not
accepted under strict moderation: what `/api/v3/comments` leaves out) are taken
out of it with every sentence that cites them. The numbers stay as they were
worked out. Everyone gets this form, moderators too; the route reads no
identity. The ETag is the SHA-256 of the form sent.

**Where it is stored** is `src/delphi_topic_report_store.rs`. It reads completed
`topic_report_numbers` publications from the result views, `Delphi_TopicReport`
through `pd_result_artifact_wire`, and each producing job's immutable input
through `pd_topic_report_atom`. Environment, conversation, publication scope,
producer, source run, document digest, atom digest and capture time must agree.
No queue operation or numbers job runs in a request. Text result families are
not yet published, so production reads currently contain numbers only.

The SQL checks family and atom sizes before decoding them, selects at most four
captures (newest by capture time, with a requested digest included), and bounds
their combined document/atom bytes before transferring bodies to the API.
Each request re-reads storage, including cached responses; the cache is disposable.
A missing result stays `not_stored`, oversized data is 422, and a broken binding
or digest is unreadable. Migrations through 000057 are required; no migration
or grant is applied by the route.

Both switches default off: `POLIS_API_DELPHI_TOPIC_REPORT_READS=1` in polis-api
and `RUST_API_ROUTES=delphiTopicReport` in nginx. It reads the env that
`POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV` names (the named runs' env; startup
refuses without it) on its own read-only pool,
`POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL` (a login that reads `reports`,
`comments`, `conversations` and vote counts, plus SELECT on
`delphi_result_jobs`/`delphi_result_publications` and EXECUTE on
`pd_result_artifact_wire(text,uuid,text)`/`pd_topic_report_atom(text,uuid)`):
two connections, 50 ms to get one, 1 s a statement. Migration 000060 grants
the required reads to `polis_topic_report_page_reader`. Create the dedicated
route login as a member of this role. One absolute transport deadline covers the entire
request's database operation.

The participation path shares no connection and no place with it; it shares the
CPU and the database server. A request takes one of four places before anything
is read; with none free, no connection, or past its 3 s
deadline it is 503 `polis_err_topic_report_busy` with `Retry-After: 1`. nginx
lets 20 a second through, and 40 more at once, and answers the same itself over
that. The connection goes back before anything is put together. One form is made
at a time, off the runtime's threads, and the process then makes none for nine
times as long as it took (at most 2 s); up to 64 forms and 16 MiB are kept, and a
refusal as a form is. At most three requests make one or wait to, so one place is
left for those whose form is kept.
`slower_reads_cannot_occupy_next_statement_slots` holds this route's pool full
beside the next comment. `delphiTopicReportServed`, `delphiTopicReportFallback`
and `delphiTopicReport` are on `/health`.

### Statement importance (off by default)

`GET /api/v3/statements/importance?conversation_id=…` returns
`statement-importance/1`: `schema`, `conversation_id`, `read_at_ms` (database
statement start, Unix milliseconds) and `statements`, ordered by `tid`.
Each statement has `tid`, `important` (participants whose latest vote is marked
`high_priority`) and `voters` (participants with a vote, latest vote each).
These count participant numbers, not verified people. No vote signs, identities
or statement text are exposed. Latest means greatest non-NULL `created`; tied
creation times prefer `high_priority` in descending order.
Only active, unmuted (`velocity > 0`), participant-visible statements are included:
`mod >= 1` with strict moderation, `mod >= 0` otherwise. Visible statements with
no votes have both counts zero. A missing conversation returns 404; an empty one
returns `statements: []`. Resolution, visibility and counts share one SQL
statement snapshot. The response
is all-or-nothing with a 10,000-statement bound; larger reads hand back.

Enable only with both `POLIS_API_STATEMENT_IMPORTANCE_READS=1` and nginx
`RUST_API_ROUTES=statementImportance`; defaults stay off. Set the explicit
`POLIS_API_STATEMENT_IMPORTANCE_DATABASE_URL` to a read-only database DSN. The
route has its own two-slot read-only pool (15 ms acquire, 50 ms statement,
75 ms request bound), no identity lookup, and no resource dependency on the
participation pool. Saturation, database errors and unsupported requests return
502 internally so nginx hands back to Node. Node has no handler here; its
existing unmatched-route proxy determines the final response. A sealed fixture
without the static-file upstream returns a proxy 502, while the nginx test also
checks a Node 404. Enabling this switch does not add a Node handler. Cookies and bearer headers
do not change these public aggregate counts. GET/HEAD only, no request bodies,
exactly one alphanumeric conversation_id of at most 100 characters.

`conformance/statement-importance-run.sh` exercises the HTTP contract on an
isolated aggregate-only metadata fixture; it is not a Node parity recording.
The nginx suite covers default-off, opt-in, deduplication, method/body admission
and the 502-to-Node-404 path. The database suite covers query bounds, real lock
shedding, read-only enforcement and independent writer/next-statement resources.


### Legacy Delphi job logs

`POLIS_API_DELPHI_LOGS_READS=1` and `RUST_API_ROUTES=delphiLogs` opt in to
`GET`/`HEAD /api/v3/delphi/logs?job_id=…`. Both are off by default. This route
requires `DELPHI_RESULT_BACKEND=postgres`, `DELPHI_RESULT_ENV` and
`POLIS_API_DELPHI_LOGS_DATABASE_URL` (a primary read login with the existing
result views and queue read functions). `DELPHI_RESULT_SCOPE`, when set, must
match Node. Identity reads use `POLIS_API_DELPHI_LOGS_AUTH_DATABASE_URL`, falling
back to the ordinary read DSN, through a separate pool. OIDC JWKS, participant
verification and `ADMIN_UIDS` must match Node as for the run-record route.

The result pool has two slots, 15 ms acquire and 200 ms statement bounds. The
identity pool has one slot, 15 ms acquire and 50 ms statement bounds. The whole
request has a 750 ms deadline. Neither pool shares participation connections;
all sessions are read-only. Native rows take precedence over archived controls;
job lookup and latest-attempt logs use one repeatable-read snapshot. Native logs
retain the first 1,000 entries before filtering stdout/stderr, as Node does.

The existing response fields and moderator rule are preserved. A complete
legacy archive is limited to 4 MiB and the response to 1 MiB. Unsupported archive
attributes, date grammars, credentials, bounds and database failures hand back
to Node with 502; no partial logs are returned. Naive legacy ISO timestamps are
handled only with explicit `TZ=UTC`; other time zones hand back to Node. No
writer, schema, result contract or production switch changes.


Run `queue-rs/polis-api/conformance/delphi-logs-run.sh result.json` with a unique
`COMPOSE_PROJECT_NAME`, `POLIS_RECOVERY_PG_PORT`, and local
`DELPHI_LOGS_NODE_IMAGE`, `DELPHI_LOGS_POSTGRES_IMAGE`, and
`DELPHI_LOGS_API_IMAGE` (built with `fixture-clock`). It replays all 272
Postgres baseline cases unchanged and compares every log case through Rust,
then adds native attempts, moderator controls, archive precedence and the
pre-filter entry limit. Its reader login has only the existing executor role.
The shared CLI differential retains its DynamoDB fixture and therefore checks
this route's disabled fallback; it does not claim Postgres log-serving coverage.

### PostgreSQL legacy topics

`POLIS_API_DELPHI_READS=1` and `RUST_API_ROUTES=delphiRead` remain off by default.
With `DELPHI_RESULT_BACKEND=postgres`, also set `POLIS_API_DELPHI_TOPICS_DATABASE_URL`
to a primary reader with EXECUTE on `pd_result_page` and SELECT on `reports`
(`report_id`, `zid`), `DELPHI_RESULT_ENV`
and optional `DELPHI_RESULT_SCOPE`. Both database URLs must point to the same primary database in PostgreSQL mode.
The report lookup retains its separate one-slot pool; the new result pool has two read-only slots, 15 ms acquisition and 200 ms statement
limits, and the whole request is bounded to 750 ms. It shares no participation pool.

The legacy response groups by model/date, keeps last topic per layer/cluster, counts
all items, and takes its job UUID from the oldest narrative index row. Narrative and
topics are separate reads, as in Node; this is not an immutable run-result contract.
Numeric object keys preserve JavaScript order. Missing fields stay absent, stored nulls
stay null. Local-time ISO dates require `TZ=UTC`; unsupported date/coercion/prototype
shapes, ambiguous scopes, over 1,000 source rows or 512 KiB of tagged source, and all
query failures hand back to Node with 502. The SQL byte check runs before rows
are transferred to Rust. No partial result is returned. DynamoDB
mode retains validation-only serving. Public auth headers are ignored in PostgreSQL
mode as they are in Node. No handler, schema, writer or production setting changed.

Conformance with locally built Node, migrated Postgres and fixture-clock API images:
```sh
COMPOSE_PROJECT_NAME=topics-proof POLIS_RECOVERY_PG_PORT=28241 \
DELPHI_TOPICS_PG_NODE_IMAGE=topics-node:local \
DELPHI_TOPICS_PG_POSTGRES_IMAGE=topics-postgres:local \
DELPHI_TOPICS_PG_API_IMAGE=topics-api:local \
queue-rs/polis-api/conformance/delphi-topics-pg-run.sh /tmp/topics-results.json
```
The runner replays the unchanged Postgres baseline and checks Rust response bytes,
served/fallback counters, overwrites, ordering, nulls, publication replacement and
an explicit bounded fallback. Images use generated fixtures only.

## PostgreSQL narrative reports

With the existing `POLIS_API_DELPHI_REPORTS_READS=1` and
`RUST_API_ROUTES=delphiReports` switches, `DELPHI_RESULT_BACKEND=postgres`
enables bounded reads of `/api/v3/delphi/reports`. Both switches remain off by
default. The response preserves Node's public access, job selection, section
filters, property ordering and stored timestamp strings, including microseconds
and offset spelling. No timestamp is converted to a Date. The latest timestamp
within each run uses string comparison; run ordering uses Node's characterized
timestamp collation. Unsupported characters remain on Node.

`POLIS_API_DELPHI_NARRATIVES_DATABASE_URL` selects an independent two-connection
result pool; `POLIS_API_DELPHI_REPORTS_DATABASE_URL` selects the separate
one-connection validation pool. Both URLs must use the same primary as Node.
The result login requires EXECUTE on `pd_result_page` and SELECT on `reports`;
sessions are read-only. No participation pool is used. Requests hand back to
Node on a pool/query failure, conflicting scopes, unsupported values, more than
1000 family rows, over 512 KiB of input, or over 1 MiB of output. The complete
request deadline is 750 ms, with a 200 ms result statement timeout.

`conformance/delphi-reports-pg-run.sh` runs the unchanged Postgres baseline plus
native publication, timestamp, grouping, filter and bounded-handoff checks.
It requires unique compose/port settings and the three local fixture images.

The staged [vote read routes](VOTES-READ.md) cover latest/history responses under
`votesRead`, off by default. The route note names the identity quirks, bounded
read pools, exact response subset and Node hand-back conditions.

The staged [featured participants route](VOTES-FAMOUS.md)
(`GET /api/v3/votes/famous`, the legacy participation client's poll for the
participants it draws by name) is behind `POLIS_API_VOTES_FAMOUS_READS` and
the nginx selector `votesFamous`, both off by default. It reads the math
through the shared three-second generation cache, keeps Node's two process
caches by Node's rules, runs on two read-only pools of its own, and names the
reason of every request it hands back to Node. The route note lists what Node
does step by step, what is copied, the fields of external-id participants the
reply carries, and the replay.

Conversation link pages (`/iip/:conversation_id`, `/iim/:conversation_id`) have independent default-off switches and read-only pools. See [LINK-PAGES.md](LINK-PAGES.md) for the contract, admission limits and replay.

Current participant rows: [contract and admission](PARTICIPANTS-READ.md).

Social participant rows: [contract and admission](PTPTOIS.md).

Participant invitation CSV: [contract and admission](MY-INVITES-CSV.md).

Bucket membership and group locations: [contract and admission](MATH-MEMBERSHIP.md).

Conversation HTML pages: [contract and bounded admission](CONVERSATION-PAGES.md).


## Run without selecting a public route

The web deployment can keep this process warm while nginx sends every request
to Node. Set `POLIS_API_START=1` and leave `RUST_API_ROUTES` empty in the shared
deployment environment. The start flag defaults to `0`; a nonempty route list
also starts the process. Only `0` and `1` are valid start values. No route switch
is derived from this flag. Keep other `POLIS_API_*_READS`, `POLIS_API_*_WRITES`
and `POLIS_API_OWNER_LIST` switches off for this rollout.

The normal image build and digest-pinned deployment carry the service; no box
specific override is needed. Node, nginx and the participation client start
first; Rust starts separately without dependencies. Failed Rust startup leaves
those services running. It fails the deployment only when a Rust route is
selected; otherwise the failure is logged and the Node deployment continues.
The existing full service replacement still needs the deployment's normal
traffic drain.

Use `POLIS_API_DB_TRANSPORT=tls`, an exact `POLIS_API_DB_HOST_ALLOWLIST`, and
`POLIS_API_DB_CA_FILE=/etc/polis/rds-global-bundle.pem`. The image includes the
same digest-pinned public RDS trust store as Node and Delphi; build and every
container start verify the asset. Other certificate authorities can be supplied
at a separate path. TLS still verifies both trust and the database hostname.
No certificate is downloaded at startup. Database selection remains the
explicit API URL, then the read-only URL, then the primary URL.

Production compose fixes the common read-only pool at eight slots, with 2000 ms
acquisition timeout, 3000 ms statement timeout and 300000 ms connection lifetime.
It caps the process at 0.5 CPU and 512 MiB. Node's participation pools remain
separate. These bounds do not reserve database CPU or I/O; database capacity
must still be checked before serving traffic. Other route pools remain off.

The internal `GET /health` retains its existing counters and reports:

- `status` (`ok` or `degraded`) and `mathEnv`; database failure returns HTTP 503.
- `version` (release base from VERSION) and `commit`, embedded at image build.
  Standalone builds without those inputs explicitly report `unknown`.
- `pools.common`: read-only status, reachability, limit, available slots and
  acquisition/statement/lifetime bounds. Reachability is a real common-pool ping;
  it does not certify unselected routes or their pools.
- `routing.configuredRoutes` and `routing.enabledSwitches`: the process's route
  environment and names of explicit enabled route switches. These are desired
  configuration, not proof of nginx's currently loaded map.

ValidateService checks the running, non-restarting process and requires three
consecutive HTTP 200/ok/python responses with the expected revision, route
configuration, common-pool bounds and no additional enabled switches. Requests
have a four-second abort deadline. When no Rust route is selected, the same
probe logs its result but a Rust failure does not fail the web deployment.
Rust startup failure likewise logs and continues after Node starts. Once a
route is selected, Rust startup and health are required. Invalid deployment
configuration (including unverified database transport) is still rejected.
Node's existing readiness checks remain required in every case.
Health bypasses served/failed route counters, so all-off ingress probes must
leave those counters unchanged. Check nginx's current/routes separately.

The service has no host-published port or logging override. Its logs inherit
the web host's existing Docker awslogs group and stream. To include warm startup
and failure messages, which do not all carry `service=polis-api`, use:

```sh
docker-compose -f docker-compose.yml -f docker-compose.images.yml logs polis-api
```

Read the deployment hook output for image pull and startup failures from
AfterInstall and health results from ValidateService.

An all-off stop uses the existing drained switch helper with an empty list;
`POLIS_API_START=0` plus empty routes keeps it stopped on the next deploy. A
profile-enabled project `--profile rust-api down` removes it with the other
services; a plain `down` can leave it running. The web AfterInstall hook enables
that profile for teardown, even when the next start flag is `0`.

On SIGTERM (what `docker stop`, `down` and the deploy send) or SIGINT, the main
process stops accepting connections, serves the connections the kernel had
already completed, and hands back (502, marked on `POST /api/v3/votes` and
`POST /api/v3/comments`) any write it has not yet dispatched. It exits as soon
as no request is being read or answered, no dispatched write is running and no
notification is queued, or after 14.5 s, printing `polis_api_stopping` and then
`polis_api_stopped` (whether it drained, and what it left). The shadow role
prints `shadow_stopping`, stops accepting copies, and waits at most 7.5 s for
the observations it has begun to print their lines: a copy's line follows its
read-back of what Node stored, 2 s after the copy arrived, or 10 s after when
Node's row is not there at the first look. Each observation still in flight at
7.5 s gets one line of its route with `outcome: "stopped"` and where it was in
`reason` (`in_handler`, `before_readback`, `before_retry`), carrying nothing
the observation had found; then `shadow_stopped` gives the counts (`kept`,
`stopped` by where, connections still being read). A copy whose row Node has
stored by the first look is always kept, and of those waiting for the second
look, the ones that arrived at least 2.5 s before the stop: three in four, with
copies arriving evenly. Blocking work still running is not waited for more
than 0.5 s after that, so a stop ends inside its window before SIGKILL: 16 s
for polis-api (its `stop_grace_period` in docker-compose.yml), Compose's
default 10 s for the two shadow services.

Why 14.5 s: a vote dispatched just before the stop resolves on its writer
(commits or rolls back) within 14 s: up to 5 s waiting for a writer
connection, up to 5 s setting one up (or checking an idle one), then the vote
transaction's three statements and its COMMIT, at most 1 s each (the writer
pool's statement timeout; a lock wait is 100 ms of it). The drain waits that
and half a second more, so the stop never cuts a dispatched vote before its
COMMIT: a vote answered 202 (outcome unknown) at its 1 s deadline is stored,
or not, before the process exits. An idle process still exits at once.

Before rolling back to a release at or before 2.42.2, stop the service explicitly
on each web host, using the current Compose files and project:

```sh
docker-compose -f docker-compose.yml -f docker-compose.images.yml stop polis-api
```

Those older hooks do not enable the profile during teardown and cannot remove
the old container themselves. The explicit stop leaves it stopped across the
rollback. Never stop Rust before selected traffic drains; first use the drained
switch helper with an empty list when any route is selected.

## Vote writer: the shadow role and observe mode

`POLIS_API_POST_VOTES` selects the vote writer's mode: unset, empty or `0` is
off, `1` is live (it serves `POST /api/v3/votes`), and `observe` is observe
mode. Any other value stops the process at startup; before observe existed,
every value but `1` meant off.

`POLIS_API_POST_VOTES_CONVERSATIONS` names the conversations whose votes the
live writer answers: conversation codes (ASCII letters and digits, as the
request's `conversation_id` names them) separated by commas, for example
`2demo1,7samplecode`. Unset or empty, the live writer answers no conversation.
It takes individual codes only: no value answers every conversation, and a
word that is not a supported code stops startup. The list limits which votes Rust writes, not which
requests Rust answers: the route checks a
session's revocation (the Treevite revocation snapshot) on every vote before
writer admission, and again before it returns a 502, so once the route is on
a revoked session is refused by Rust with its 401 for any conversation, listed
or not, and that vote never reaches Node. An otherwise eligible vote for any
other conversation (another code of a listed conversation included) is handed
back, marked `X-Polis-Vote-Dispatch: not-started`, right after its body is
read: before the writer verifies its token or membership and before it takes
any connection. nginx then gives it to Node, as every hand-back. Its access
line records the unlisted classification as `"handback":"conversation_unlisted"`
without the code. A value
that is not one of these (a space, an empty item, a repeated code, a code over
100 characters) stops the process at startup with a message that names the
setting and not its value. The list is read only by the main role with
`POLIS_API_POST_VOTES=1`: with the writer off, or in observe mode, it is never
read. The cost of an unlisted vote is one more hop inside the box: nginx to
polis-api, which parses the body and answers 502, then nginx to Node. Any
harness or fixture that starts the live writer and expects votes to be written
(a fault harness, a load run, a local stack) must set the list too, to the
fixture's code (or codes). An empty list permits no Rust vote writes.

The main process checks each enabled vote writer pool before serving requests.
Startup refuses an invalid writer setting, a pool that cannot connect, a writing
pool on a standby or in a read-only transaction, or a login missing a required
right. The check reads privileges on the writer's login and calls
`now_as_millis()` in a read-only transaction. It takes no participant lock
and spends no sequence value. One 20-second deadline covers runtime setup,
key, password and CA file reads, all pool checkouts and cleanup before the
check-only command exits.

Run `polis-api --check-vote-writer` with the service's settings and mounts to
check the writer without starting a listener. It prints one line on standard
output and leaves standard error empty.

| Output | Exit code | Meaning |
| --- | --- | --- |
| `vote writer check: off` | 0 | This role would start without a live vote writer. |
| `vote writer check: ok` | 0 | All enabled writer pools passed. |
| `vote writer check: refused: <name>` | 3 | The name identifies a setting, pool or missing right. A check that runs out of time names `deadline`. |

With the live writer, `/health`'s `postVotes` also carries `switches`
(`identityNoWrite`, `firstContact`, `wait`, each true or false),
`conversations` (`{"mode":"none","count":0}` or `{"mode":"list","count":N}`;
never a code), `startupCheck` (`passed`) and
`handedBackUnlisted`, the final Rust 502 responses for unlisted conversations
(also counted in `handedBack`). A response rewritten to 401 contributes to
neither counter. These counts do not measure receipt by Node or identify
listed votes by subtraction. Off or in observe mode, none of
these keys is there. With `postVotes` selected, the deploy check
(`scripts/validate_service.sh`) reads the same switches and the list's mode and
count from the composed settings of the main polis-api and refuses a box whose
`/health` says anything else, or whose startup check has not passed.

`POLIS_API_ROLE` selects the process: `main` (the default) or `shadow`. The main
role refuses `observe`. The shadow role is its own process, run as its own
Compose service with its own CPU and memory limits, and listens only on
`POLIS_API_SHADOW_LISTEN`. It refuses `POLIS_API_POST_VOTES=1`, builds no other
writer, and configures no read route whatever switches its env file carries
(the one exception is the word `observe` on a read handler's switch: see "Reads:
the shadow role's read lanes" below). It
serves `GET /health` and copies of votes: `POST /api/v3/votes` carrying
`X-Polis-Shadow: votesShadow`, as nginx's mirror sends them. Nothing in this
release sends it copies: no service runs with the shadow role and no route
selects it.

A copy is answered `204 No Content` at once, before any database work. Then, in
a lane of at most 32 observations and `POLIS_API_SHADOW_MAX_PER_SECOND` per
second (required, 1 to 10000), it runs through the same route prelude and vote
handler as a live request:

- Admission, the follow-on lane and next-statement selection are the live
  writer's own code, on the same `reads` limits (2 connections, 100 ms acquire,
  100 ms statements, the 250 ms admission deadline and the 1 s reply deadline).
  The statement voted on counts as voted, as it does after the live writer's
  commit and after Node's insert, whether or not Node's commit is visible yet.
  With the writer live, the statements, their text and their order are
  unchanged.
- Observe mode never appends, stars, updates notification state or inserts the
  no-more-comments row. It builds neither the writer pool nor the notification
  pool, so none of those has a connection to run on; both of its pools are
  read-only sessions as the backstop.
- After selection it holds no connection and no priority generation. At 2 s
  after receipt (and once more at 10 s if nothing is there yet) it reads back
  the vote Node stored for the same member and statement, in a window anchored
  on database time read at the copy's arrival, and classifies it through the
  storage convention: `same`, `ambiguous` (rows disagree: a quick change of
  vote), `different`, `absent`, `unavailable` or `not_checked`.

One `shadow_observation` line is printed per copy, with `listener: "shadow"`:
the request id, the outcome (`would_serve`, `would_hand_back`, `would_fail`,
`shed`, `not_observed`), the would-be status and its reason, durations, the
conversation id, whether a next statement would be served and its counts,
the membership class and the readback class. It never carries the vote value,
a participant id, a statement id (neither the one voted on nor the next one:
beside the conversation id and the time, one picks out a row of the
conversation's public votes), comment text, a token or a header value. The
readback and the membership class use the statement in process. Every other line
the shadow prints is marked as the shadow's too (`service:
"polis-api-shadow"` and `listener: "shadow"`, or an event name starting
`shadow_`), so no query that counts the main process's vote lines counts them.

The shadow's `/health` reports `role: "shadow"`, `postVotes.enabled: false`
(enabled means serving participants), `postVotes.mode: "observe"`, its
counters, its two pools (`reads`, `readback`, both `readOnly: true`) and the
lane (`listening`, `inFlight`, `capacity`, `maxPerSecond`, and the request heads
it could not parse). The main process's `/health` reports `postVotes.mode`
(`off` or `live`); `postVotes.enabled` is true only when live.

The writer, live or observe, verifies participant tokens with the key in
`POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE` when that is set, and otherwise with
the participant keys the process already loads at startup (`JWT_PUBLIC_KEY` or
`JWT_PUBLIC_KEY_PATH`), as the participant read routes do. With neither, a
selected writer refuses to start. `POLIS_API_WRITER_PRIORITIES_CACHE_BYTES`
bounds the writer's priorities cache (default 256 MiB) for a process with a
smaller memory limit.

### Today's draw, made again by the routing library (opt-in)

`POLIS_API_ROUTING_COMPARE_CONVERSATIONS` lists 1 to 51 conversation codes
(letters and digits, 1 to 64 each, separated by commas or white space; a
repeat is dropped), as the Delphi shadow's benchmark list does. Unset or empty
is off; any other value stops the shadow role at startup, naming the key and
an entry's position, never its text. It is read only by the shadow role, with
`POLIS_API_POST_VOTES=observe`; the main role never reads it, and Compose pins
it empty on `polis-api` and `polis-api-shadow-reads`. Nothing sets it in this
release.

For a copy whose own conversation code is on the list (exact match, no
lookup), straight after the observed selection, the typed routing library's
rule `stored-weights/1` draws again on the same weights, the same candidates
in the same order and the same unit, and the two choices are compared. It adds
no statement, connection or pool: it runs one at a time off the runtime
threads, the copy waits at most 100 ms for it (a draw that runs longer ends
by itself, and no other starts until it has), it sheds itself first (one
already running, more than 20,000 candidates), and it keeps nothing but
counters. A copy of a conversation
not on the list has nothing computed, and its line is the line with the key
unset.

A compared copy's `shadow_observation` line gains eight keys after every other
key: `routing_rule` (`stored-weights/1`), `routing_compare` (`compared`,
`refused`, `no_selection`, `too_many_candidates`, `shed` or `timed_out`),
`routing_generation` (`same` where the library ran: both sides drew from one
generation), `agrees_with_today` (true or false when compared),
`routing_refusal` (the library's refusal by name), `routing_p_band` (the
library pick's probability, in decades), `routing_candidates_band` and
`routing_config` (16 hex: a digest of the rule and the sorted list). No
participant, comment id, vote, unit, weight or candidate list is written.
`/health` gains `routingCompare` (the rule, the list's size, the digest and
the counts) only when the key is set.

#### Drawn again from stored scores (opt-in, with the list above)

A comment scores job (the worker on the box that runs the math) stores every
comment's score for a conversation, and the loader ("Comment routing plans",
below) holds the newest stored scores in this process. With the loader on, a
listed copy has a second draw, in the same task and with the same candidates
and unit, from those scores, and its choice is compared with today's too. This
is the whole path the scores take, seen end to end: the math engine's update
read, the job, the stored bytes, the notice, the load and the draw. It serves
no one.

The settings, read only by the shadow role with the list above set:

- `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL`: the switch. The primary (a replica
  cannot `LISTEN`), as a login that is a member of `polis_routing_reader` and
  of nothing else, under the same transport settings as the other
  connections. Its password is in the URL, as in the shadow's other database
  URLs, or in the file `POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE` names,
  which a container needs mounted. Unset or empty is off, and the line,
  `/health` and the connections are as described above.
- `POLIS_API_ROUTING_COMPARE_RULE`: the rule whose stored scores are drawn from:
  its canonical text, as the scores worker's rule list has it, or its name
  (`stored-weights/1`, `uniform/1`, `symmetric-gic-floor/2`) for the rule with
  its default parameters. Unset: `stored-weights/1`.
- `POLIS_API_ROUTING_WEIGHTS_ENV`: the queue env the scores are stored under,
  the worker's `QUEUE_ENV`. Compose makes both from `POLIS_MATH_QUEUE_ENV`
  (default `math-1`).
- `POLIS_API_ROUTING_PLAN_CACHE_BYTES`: the most the loader holds. Compose gives
  this service 64 MiB, which fits its memory limit; the program's own default
  is 256 MiB.

Compose gives them to `polis-api-shadow` alone and pins them empty on
`polis-api` and `polis-api-shadow-reads`; the deploy hook refuses a composition
that has one of them on another polis-api service.

**What can go wrong stays here.** A wrong setting is one
`routing_weights_not_started` line whose `reason` is a word for the setting and
never its value (`compare_rule`, `queue_env`, `cache_bytes`,
`cache_bytes_too_small`, `database_connection`,
`no_listed_conversation_exists`, `loader_thread`). A refused login or a lost
connection is a `routing_weights_session_ended` line and the loader's backoff.
The process starts, and every copy is observed and compared as above, whatever
happens to the loader.

**The list is codes, the scores are by number.** The numbers are read once, at
the start, in one statement on the read-back's connection, and again only after
a failed read (`routing_weights_conversations_not_read`, then the backoff). A
code's number never changes. So a copy adds no statement and no lookup: it uses
the conversation number its own admission found.

**What the line says.** Four keys, after the eight above, on every listed copy
once the loader's settings could be read:

- `routing_stored_rule`: which rule, as the SHA-256 of its canonical text (the
  loader's lines call it `rule_sha256`).
- `routing_stored`: `agrees`: the choice is today's. `differs_at_equal_update`:
  it is not, though the scores are for the same math update as the weights
  today's draw used. `differs_when_behind`, `differs_when_ahead`: it is not, and
  the scores are for an earlier update, or a later one.
  `differs_update_unknown`: it is not, and the updates cannot be compared
  (today's draw read no stored math, or the loader has read that the
  conversation's update numbers started again since the scores were made).
  Otherwise the word for why nothing was drawn: `not_started`, `no_plan` (nothing stored or loaded yet),
  `not_configured`, `lock_busy`, `lock_poisoned`, a refusal by name
  (`needs_baseline` and the others of `Fallback`), `timed_out`, `task_failed`,
  or the first comparison's own `no_selection`, `too_many_candidates` or
  `shed`.
- `routing_stored_behind`: how many math updates the scores are behind the
  weights today's draw used, in a band: `0`, `1`, `2_9`, `10_99`, `ge_100`, or
  `ahead`.
- `routing_stored_p_band`: the chance the stored draw's own choice had, in
  decades; not the chance those scores gave today's choice.

For `stored-weights/1` the stored scores are the math engine's own weights, so
at the same update the two choices must be the same: **one
`differs_at_equal_update` for that rule is a defect** in what captured, stored,
loaded or drew them, with the one exception below. For any other rule it is the
rule choosing differently.

`agrees` at `0` shows that the scores are right only where there was something
to choose: with one candidate (`routing_candidates_band` `1`) any scores give
today's choice, so count without those copies.

**The exception: a false "equal".** Updates are compared by number. If a
conversation's stored update counter goes down (a restart of the math engine
does not do that), its numbers start again, and the scores held are still of the
old ones. A copy at an update whose number is the held one's is then compared as
equal though it is another update: `differs_at_equal_update`, or `agrees` at
`0`. It lasts while today's update keeps that one number, and ends at the first of
three things: the math engine's next update of the conversation (the scores are
then called behind, by a count across the two numberings); its next result
stored and loaded; the loader reconnecting after the scores worker has
superseded the old chain. Nothing else tells the loader, so there is no limit in
time: in a conversation where voting has stopped, with the worker off or its
jobs refused, it does not end. `differs_at_equal_update` for one conversation
whose `weights_tick` went down since its scores were loaded is this and not a
defect.

No participant, comment id, vote, unit, weight or candidate list is written.
One 100 ms bound covers both draws, and the first draw's result stands if the
second is slow or fails. `routingCompare` gains `storedScores`: the digest, the
loader's counts, and how many draws agreed and differed, at the same update and
otherwise.

Tests: `stored_scores` in this crate; one of them starts the shadow role itself,
in a process with a deployment's settings. The committed bytes
(`polis-routing-draw/tests/fixtures/stored-scores-1.json`) are written and
checked by the scores side, from the priorities beside them.

### Identity, observed on a copy of a vote (opt-in)

`POLIS_API_POST_VOTES_IDENTITY=observe` adds identity observation to the vote
observer. Unset, empty or `0` is off, and the line, `/health` and the pools
above are exactly as described; any other value stops the shadow role at
startup, as does `observe` without `POLIS_API_POST_VOTES=observe`. The main
role never reads it. Nothing sets it in this release.

The vote writer hands a request back to Node when it cannot place who sent it:
no token (a person's first vote), a token its verifier refuses (issued for
another conversation, bound to an external id, or an account's provider token),
a body that names an external id (`xid`), or a verified token the membership
read finds no member for. Node creates the user and the participant for the
first vote; Rust's staged admission (`polis_auth::admission`) is switched off.
For a copy handed back for one of those reasons, identity observation decides
what that admission would decide, and reads what Node left:

- **The decision, by reads alone.** `polis_auth::admission::Snapshot::decide`
  runs the reads `admit` runs for the participation entry and stops where
  `admit` would write: create a user and a participant, create a participant
  for a user that exists, find the existing member, or refuse (a closed
  conversation, before anyone is created; an external id required and absent;
  an external id not on the allow-list; an account that may not take part by
  external id; a Treevite conversation). It is what `admit` would decide at one
  instant with nobody else joining: it cannot know the user number a new user
  would get, the final open check `admit` makes after its writes, a concurrent
  first request for the same identity, or a write that fails. A token that does
  not verify with the participant key (an account's provider token among them)
  is not decided.
- **One read-only transaction, bounded by the server.** Every read of a
  decision, and of each look of the read-back, runs in one `REPEATABLE READ
  READ ONLY` transaction with `statement_timeout` and `lock_timeout` of 100 ms,
  `idle_in_transaction_session_timeout` of 1 s and `transaction_timeout` of
  2 s, on a third read-only pool (`identity`, one connection) that admission
  and the vote read-back never use. At most 64 identity copies decide or wait
  at once; a copy beyond that is not decided and says so.
- **Why the membership read refused**, for a verified token: whether the
  conversation uses Treevite, and whether the holder's participant row matches
  the token, is absent or carries another number. `reason` stays
  `not_a_participant`.
- **What Node left**, at the same 2 s and 10 s as the vote read-back: found by
  the request's own identity where it has one (a token's user, the user an
  external id is bound to), and otherwise among the conversation's eight newest
  participants by number, taking those created inside the window that have a
  vote on the copy's statement. `created`, `found`; and `none`, `ambiguous`,
  `unavailable`, `no_anchor` and `not_checked`, which are unknown: never
  agreement and never disagreement. A row found by number is an inference:
  the new participant may be somebody else, and Node may have created nobody
  for this request (it failed and was sent again; it was refused beside
  another new voter). Such a match is never `agree`: it is `agree_by_number`
  when the one match stored the copy's own vote and `unknown` otherwise, and
  it has a counter of its own in `/health`. Only an agreement found by the
  request's own identity is agreement.
- **An external id** is read out of the body into a type that cannot be
  formatted, sent to the database only as a bound parameter, and dropped when
  the read-back ends. In the same transaction as each statement that binds
  one, and just before it, the process reads every setting of the server that
  can cause a statement, its parameters, its plan or its parse tree to be
  written to the server's log: `log_statement`, `log_min_duration_statement`,
  `log_min_duration_sample`, `log_transaction_sample_rate`,
  `log_parameter_max_length`, `log_parameter_max_length_on_error`,
  `log_min_messages`, `debug_print_parse`, `debug_print_rewritten`,
  `debug_print_plan`, and the three lists of preloaded libraries
  (`shared_preload_libraries`, `session_preload_libraries`,
  `local_preload_libraries`, for `auto_explain` and `pgaudit`). Where any of
  them could write the external id there, or cannot be read, that statement
  is not sent: the copy reads `unavailable`. A setting turned on while the
  process runs is therefore seen by the next statement. A database user that
  may not read `shared_preload_libraries` and `session_preload_libraries` (an
  ordinary role sees neither in `pg_settings`; a member of
  `pg_read_all_settings` sees both) reads them as missing, so for such a user
  no external id is sent at all. The settings are also
  read once at startup for the event
  `shadow_post_votes_identity_database_logging`, which names the setting, and
  `/health` reports the last reading and when it was taken.

The copy's `shadow_observation` line keeps every key it has, in order and with
the same meaning (a copy with an external id is still `would_hand_back` with
reason `shape_keys`), and gains these after them; each is a number, a boolean,
null or a word from a closed set, and null on a copy that is not an identity
copy:

| Key | Values |
| --- | --- |
| `id_basis` | `one_instant_reads` |
| `id_entry` | `none`, `xid`, `anonymous_token`, `xid_token`, `standard_user_token`, `foreign_token`, `refused_token` |
| `id_token_scope` | `this`, `other`: the conversation code the token was issued for |
| `id_decision` | `create_user_and_participant`, `create_participant`, `found`, `refuse`, `cannot_decide`, `unavailable`, `shed` |
| `id_refusal` | `closed`, `xid_required`, `xid_not_allowed`, `xid_account`, `treevite`, `unknown_conversation`, `xid_invalid`, `other` |
| `id_why` | `token_unverified`, `xid_lookup_disabled`, `logging_settings_unread`, `reads_failed`, `waiting_full` |
| `id_zid` | the conversation the decision resolved |
| `id_xid_required`, `id_xid_allowlist`, `id_treevite` | the conversation's rules, as booleans |
| `id_xid` | `none`, `bound`, `unbound`, `not_looked_up` |
| `id_member` | whether the decision saw a participant row for the identity |
| `id_member_treevite`, `id_member_row` | for `not_a_participant`: a boolean, and `matches`, `absent`, `differs`, `unknown` |
| `id_fields` | whether the copy's vote fields parse |
| `id_decision_ms`, `id_readback_s` | durations |
| `id_node` | `created`, `found`, `none`, `ambiguous`, `unavailable`, `no_anchor`, `not_checked` |
| `id_node_xid` | `bound_here`, `bound_elsewhere`, `bound_no_number`, `unbound` |
| `id_node_vote` | `same`, `ambiguous`, `different`, `absent`, `unavailable`, `not_checked` |
| `id_timing` | `before_node`, `after_node`: whether the decision's snapshot already held the row Node created |
| `id_compare` | `agree`, `agree_by_number`, `expected_difference`, `differs`, `unknown`: was a participant created |

No key carries a participant number, a user number, an external id, a token, a
name, an address, a vote value or any text. `/health` gains `postVotesIdentity`
(its counters, how many copies wait, the last reading of whether external ids
may be looked up and when it was taken, and its one pool); `postVotes.pools` stays `reads` and `readback`, and the status
does not depend on the identity pool.

## Reads: the shadow role's read lanes

Three read handlers can be observed on copies of real requests, as the vote
writer is: nothing is served from an observation, and Node answers every
participant as before. A read handler's own switch gains one value for it,
`observe`, which only the shadow role acts on:

| Route | Switch | Selector name (`X-Polis-Shadow`) | Lane's rate (required with the switch) | Database (required with the switch) | `/health` key |
|---|---|---|---|---|---|
| `GET /api/v3/votes` | `POLIS_API_VOTES_READS=observe` | `votesReadShadow` | `POLIS_API_SHADOW_VOTES_READ_MAX_PER_SECOND` | `POLIS_API_VOTES_READ_DATABASE_URL` | `getVotes` |
| `GET /api/v3/comments` | `POLIS_API_COMMENT_READS=observe` | `commentsReadShadow` | `POLIS_API_SHADOW_COMMENTS_READ_MAX_PER_SECOND` | `POLIS_API_COMMENTS_DATABASE_URL` | `getComments` |
| `GET /api/v3/nextComment` | `POLIS_API_NEXT_COMMENT_READS=observe` | `nextCommentShadow` | `POLIS_API_SHADOW_NEXT_COMMENT_MAX_PER_SECOND` | `POLIS_API_NEXT_COMMENT_DATABASE_URL` | `getNextComment` |

`POLIS_API_PARTICIPANT_READS=observe` makes the lanes verify participant
tokens, as `1` does for the main role, with the key in
`POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE` or the participant keys the process
loads, and `POLIS_JWT_ISSUER` and `POLIS_JWT_AUDIENCE`. Without it a request
that carries a participant token is recorded as `participant_reads_off`.
`READ_ONLY_DATABASE_URL`, `ADMIN_UIDS`, `TOPICAL_COMMENT_RATIO` and
`POLIS_API_READ_JWKS_FILE` (with `AUTH_ISSUER`, `AUTH_AUDIENCE` and
`AUTH_NAMESPACE`) are read as the main role reads them for the same handler.

Every other value of these four switches does in the shadow role what it did
before, which is nothing: `1` is the main role's, and the shadow role ignores
it. The main role reads only `1` and is unchanged: `observe` there is off.
With none of the switches at `observe`, the shadow role builds no read lane and
no read pool, answers a GET with 404 as before, and prints and reports what it
did before; tests pin its lines, its `/health` and its pools byte for byte
(`src/post_votes_shadow_pinned_tests.rs`). nginx sends a copy of a read only
when `RUST_API_ROUTES` names its selector, and only to the read shadow
service, `polis-api-shadow-reads` in `docker-compose.yml`, which the web
deploy starts only then and whose lane switches it sets to `observe` exactly
for the named selectors (`file-server/nginx/ROUTING.md`, "The read shadows").
With no read selector named nothing is sent and the service does not run.

A copy is a `GET` on the route's path that carries the route's selector name.
It is answered `204 No Content` at once, before any database work. Then, in
its route's own lane (at most 8 copies observed at once, and the lane's rate a
second; a copy over either is recorded as `shed`), it runs through the same
route prelude and handler as a live request, on the lane's own pools: the
pools the main role builds for that handler, with the same limits, each a
read-only session (two of one connection for the vote read, one of two and
one of one for the comment list, one of two for the next comment). A lane
takes no slot, token or connection of the vote lane, the comment lane or
another read lane, and a test floods all three with every one of their
connections held and finds the vote and comment observations unchanged
(`src/post_votes_read_lanes_tests.rs`). The lanes share the process's CPU
with whatever else the process observes, so a process that observes votes
should not also be given the reads: Compose runs them in a service of their
own with no observer (its vote, identity and comment switches are empty), the
vote and comment shadow service has the three read switches empty, and the
web deploy and its validation refuse either service composed otherwise.

Each of the three handlers records why it hands a request back to Node: one
word of a closed set. A live request's answer is unchanged by this, byte for
byte: the hand-back is the same 502, and the reason goes only to a copy's
record. A Cookie header is never a reason: Node reads no cookie, so none of
the three does either. The reasons:

- Any of the three: `unconfigured`, `shape_method`, `shape_body`,
  `no_conversation_id`, `shape_conversation_id`, `unknown_conversation`,
  `not_a_participant`, `pool_busy` (no connection came free within the pool's
  acquire timeout), `database` (a connection or a statement failed), `deadline`.
- The credential, where a handler resolves one (`GET /api/v3/votes`,
  `GET /api/v3/comments`): `credential_shape`, `credential_scope` (a token for
  another conversation), `credential_kind` (a token of a kind the read does
  not admit: an external-id participant's), `participant_reads_off`,
  `participant_token` (the token was refused, or its conversation or its
  participant was not found), `oidc_off`, `oidc_token`. A lookup of the
  credential that the database did not answer is `pool_busy` or `database`,
  as for any other read, and never one of these.
- `GET /api/v3/votes`: `shape_path`, `me_no_token`, `no_query`, `query_size`,
  `query_repeated`, `query_key` (a key the read does not model), `xid` (the
  query names an external id), `param_pid`, `param_tid`, `me_no_user`,
  `me_membership`, `ambiguous_membership`, `many_rows` (the participant has
  more than one row), `conversation_code` (a code that is not the
  conversation's own), `schema`.
- `GET /api/v3/comments`: `report_id`, `param_moderation`, `moderation_body`,
  `identity_parameter`, `moderation_key`, `param_mod_in`,
  `param_voting_patterns`, `param_mod_gt`, `moderation_mod_gt`,
  `moderation_pid`, `param_pid`, `param_tids`, `param_mod`, `param_limit`,
  `param_offset`, `negative_offset`.
- `GET /api/v3/nextComment`: `lang` (the query names a language and the
  translation provider is not off: `SHOULD_USE_TRANSLATION_API` is not exactly
  `false`), `param_lang` (a language that is not one plain ASCII string of 1
  to 10 characters, or that starts or ends with a space), `pid_parameter` (a
  `pid` key; a `not_voted_by_pid` that is not minus one or a plain participant
  number; a participant number with no token, or not the token's own), `xid`,
  `query_key`,
  `param_without`,
  `param_initial_tid`, `plain_off`, `initial_voted`, and for a token the
  verifier refused, its class: `credential_kind` (an external-id
  participant's), `account_token` (a signed-in account's), `credential_scope`
  (another conversation's), `credential_shape`, `token_refused` (a
  participant's token refused by its signature or its expiry).
- The route prelude, before a handler: `revoked`, `not_https`,
  `body_unmodelled`, `parameter`. The lane: `rate_cap`, `lane_full`.

One `shadow_observation` line is printed per copy, with the same keys in the
same order for the three routes (a key a route has no value for is null):
`message`, `listener`, `service`, `env`, `shadow` (the selector name), `route`,
`request_id`, `outcome`, `status`, `reason`, `queue_ms`, `handler_ms`, `db_ms`,
`total_ms`, `zid`, `rows`, `selected`, `remaining`, `total`, `weights_tick`.

- `outcome` is `would_serve` (the live handler would answer 2xx or 304),
  `would_hand_back` (502: Node would answer), `would_answer` (the prelude
  would answer without the handler: a redirect to HTTPS, a refused body, a
  revoked session), `would_fail` (another 5xx) or `shed`. `status` is the
  would-be status, and `reason` is null only for `would_serve`.
- `handler_ms` is the prelude and handler; `db_ms` is the part of it spent on
  the lane's pools (waiting for a connection, opening one when the pool has
  none idle, and the statements); `queue_ms` is from the copy's arrival to the
  start of its observation, and `total_ms` from its arrival to its end.
- `zid` is the conversation's number, once the handler has read it.
- `rows` is `none`, `one` or `many` for the vote read and the comment list:
  the class, never the number.
- `selected`, `remaining`, `total` and `weights_tick` are the next comment's:
  whether a comment was selected, the two counts of the answer, and the math
  generation the weights of the draw came from.

The line never carries the query string or any part of it, a participant,
comment or user number, an external id, a token, a cookie, a vote, text, a
digest or a length. A GET's query string holds a participant number and can
hold an external id: it stays in process, and the listener's own access line
records the path alone. A process that builds a read lane prints a panic's
location and never its message. A test runs the shadow role's own startup and
listener in a child process, sends it copies whose query strings, tokens and
cookies hold values nothing else could, and reads everything the process
printed on both streams (`src/shadow_reads_tests.rs`).

The live vote read hands back a participant with more than one row, because
neither of Node's queries promises an order. An observation of such a copy
also reads every row and builds and serializes the answer Node gives, then
drops it: the line keeps `outcome: "would_hand_back"`, `reason: "many_rows"`
and `status: 502`, says `rows: "many"` when that answer was built, and its
`handler_ms` and `db_ms` include that work. A live request never does this.

`/health` on the shadow listener gains one key for each lane that is built,
after the observers' keys and before `shadow`: `enabled` (always false),
`mode`, `selector`, the counters `observed`, `wouldServe`, `wouldAnswer`,
`wouldHandBack`, `wouldFail` and `shed`, `inFlight`, `capacity`,
`maxPerSecond`, and the lane's `pools` by name. Every key that was there keeps
its place and its meaning. `/health` asks no pool of a lane that is
answering: a lane has no connection apart from the ones its copies run on.
Each lane's database is asked once at startup (the event `shadow_read_lane`
prints the answer), and after that a lane reports its database unreachable,
and `status` is `degraded`, when three copies in a row failed on a connection
or a statement (a busy pool is not a failure), until a copy is answered.
While a lane is unreachable, and only then, `/health` asks its pools again,
so a lane whose database answers is reported reachable without waiting for a
copy: a deploy's health check runs before any copy can arrive.

## Build version (opt-in)

`POLIS_API_VERSION_READS=1` and nginx's `RUST_API_ROUTES=version` select
bodyless GET/HEAD `/api/v3/version`. Both are off by default. The response is
Node's six-field JSON with `Cache-Control: no-store`, including Express's
HEAD and conditional GET behavior. Unsupported methods and bodies stay on Node.
The deploy health check recognizes `version` and compares both processes' bytes.

The Rust image now builds from the repository root. It runs the same
`scripts/build_identity.py` as Node's prebuild, with the same VERSION files and
`GIT_HASH`, `POLIS_BUILD_DISTANCE`, `POLIS_BUILD_TAG`, `POLIS_BUILD_SOURCE`
arguments already passed to both images by the deployment build. Its JSON is
embedded in the binary; runtime environment changes cannot change the identity.
A plain Cargo build uses the root VERSION and Node's unknown-provenance fallback.
The route holds no database connection and does no provider or participant work.

`conformance/version-images.py` compares the real Node handler from a server
image with the Rust HTTP route, records fixtures in `polis-contracts`, and checks
HEAD, conditional GET and no-store. See its help for the two image inputs.
||||||| 1ab2922ca


### Participant signing keys

The service reads its process environment; Compose supplies the shared env file.
It does not open a dotenv file itself. Before database setup or listening, every
startup loads and validates the same RSA pair as Node, even with all routes off:

- `JWT_PRIVATE_KEY` and `JWT_PUBLIC_KEY`: PEM text, PEM with literal `\n`
  escapes, or base64-encoded PEM when the value contains no `BEGIN`.
- An unset or empty value falls back to `JWT_PRIVATE_KEY_PATH` or
  `JWT_PUBLIC_KEY_PATH`, independently for each key. Unset or empty paths default
  to `/app/keys/jwt-private.pem` and `/app/keys/jwt-public.pem`, as in Node.
  Paths must be readable inside the service container.

A nonempty value always wins, including when malformed. Missing, unreadable,
malformed, non-RSA or mismatched keys stop startup with a message naming the
setting, never its value or file path. The private key must be at least 2048
bits for RS256. Keys are parsed once and retained in memory; changing either
form requires restarting the service. Local fixtures must supply both keys too.
The private handle is reserved for future signing; this service still mints no
tokens and adds no key identifier (`kid`). Route switches remain independent.

Internal `/health` adds only `participantKeysLoaded` and
`participantPublicKeyFingerprint`. The fingerprint is lowercase SHA-256 hex of
the public key's SPKI DER encoding, independent of PEM wrapping or source form.
No key bytes appear in health or errors. To compute the same fingerprint in Node,
hash `createPublicKey(decodedPublicPem).export({type: "spki", format: "der"})`
with `createHash("sha256")` and `digest("hex")`. The small Node fixture in
`../polis-auth/tests/fixtures/participant-keys.cjs` checks that calculation and
Node-signed token verification through the loader; it needs Node but no packages.

### Atomic Treevite wave creation (off by default)

`POLIS_API_POST_TREEVITE_WAVES=1` opts into the typed `POST /api/v3/treevite/waves` writer; it requires an explicit primary
`POLIS_API_POST_TREEVITE_WAVES_DATABASE_URL`. This does not change nginx routing
or the existing GET handler. The staged request class is JSON without query
parameters, cookies, content encoding, or unknown fields, using an already
mapped OIDC identity or a verified conversation-scoped participant identity.
Content-Length framing is required; other framing or identity classes hand back before write dispatch. Missing/malformed
Bearers and the recorded parameter refusals preserve Node's responses.

Authority, owner and conversation advisory locks, numbering, parent resolution,
wave insertion, root codes and retroactive member codes share one transaction.
The member lock is the same PostgreSQL-generated key as Node's count-then-fill
helper. All invite statuses count, so consuming or revoking codes never refills
an allowance. Codes use ten independently drawn letters/digits and five
`ON CONFLICT DO NOTHING` attempts. Response order matches Node's `RETURNING *`,
including the string bigint ID, followed by `invites_created`. Numeric parameters
retain Node decimal-prefix parsing and JavaScript number range until handler
validation; integers outside PostgreSQL INTEGER receive the same handler refusal
bytes, including the requires-invites check before storage narrowing.

`POLIS_API_TREEVITE_CONVERSATION_CODE_CAP` defaults to 250000;
`POLIS_API_TREEVITE_OWNER_CODE_CAP` defaults to 1000000. Both accept positive
integer operator overrides and fail boot on invalid values. Before inserting,
the transaction derives each wave's reservation from every actual parent code
and outstanding ancestor obligation, times invites per user, plus owner invites,
with its own actual codes as a lower bound. Existing descendants reserve their
future codes before another wave is admitted. Cached size remains separate for
Node-compatible response bytes.
This reserves lazy child issuance using existing wave rows, without a quota
table. The owner total spans every conversation owned by that owner. The owner
lock serializes these checks across concurrent wave creates. A refusal is 409
`polis_err_treevite_conversation_code_cap` or
`polis_err_treevite_owner_code_cap`, with no wave/invite insert. These are
sanity stops, not surge rate limits.

Minting has its own two-slot writer pool and two-slot read-only identity pool.
The writer bounds acquisition at 100 ms, lock waits at 100 ms, statements at
500 ms and the issuance loop at ten seconds. It neither changes conversation
rows nor acquires the participant allocator lock. Its foreign-key key-share
locks permit ordinary participant-count updates. No participation connection
or rate bucket is borrowed. A deadline or insertion failure rolls back the
whole wave. Once dispatched, no result is a 502 handoff; an uncertain commit
or outer deadline returns 503 `polis_err_treevite_wave_outcome_unknown` and
must not be automatically retried. There is no operation-recovery protocol.

These guarantees require every wave writer to use the locks; the current Node
wave creator does not. The read-side switch and existing Node writer remain
unchanged. Lazy acceptance and membership discovery reconciliation are outside
this writer; this change does not establish a mixed-writer rollout guarantee.

`conformance/post-treevite-waves-run.sh` replays the Treevite recording profile
on an isolated stack, executing all thirteen wave POST cases against Rust and
Node from identical state. It preserves the Node fixture and compares response
bytes and committed wave/invite rows. Three additional integer overflow
comparisons run after the unchanged profile. Database tests additionally cover
concurrent numbering/owner caps, failure rollback, reserved future capacity,
member idempotence and separate participation resources under a parked mint
lock. This functional evidence is not a production capacity benchmark.



## Participant comment list

`GET /api/v3/comments/participant?conversation_id=…` returns an array of
`{txt, tid}` in that property order, the projection read by the participation
page. `txt` preserves database nulls. The path is a purpose-specific child of
the legacy comments route; it cannot accept moderation or report options.

It uses the plain list's active, positive-velocity and conversation moderation
rules (strict: mod = 1; otherwise mod != -1), created-only order and 999-row
default limit. There is no author exception and no moderator expansion.
The topic agenda's legacy call asks for moderation and counts, but reads only
tid and txt. That call has no ordering or default limit and expands visibility
for moderators. Those differences are recorded explicitly by the conformance
runner; this endpoint defines the plain participant list.

Off by default. Enable only this route with
`POLIS_API_PARTICIPANT_COMMENTS_READS=1` and set
`POLIS_API_PARTICIPANT_COMMENTS_DATABASE_URL`. The read pool uses
`READ_ONLY_DATABASE_URL` when provided. Both the read pool and separate identity
pool have one connection, a 15 ms acquisition bound and 50 ms statement timeout;
the complete request has a 75 ms deadline. They do not borrow connections from
vote, comment submission or next-comment pools, and make no writes.

Identity uses the comments twin's verified hybrid resolver. Participant tokens
require the existing `POLIS_API_PARTICIPANT_READS=1` verifier configuration;
mapped OIDC identities require `POLIS_API_READ_JWKS_FILE`, `AUTH_ISSUER`,
`AUTH_AUDIENCE` and the matching `AUTH_NAMESPACE`. Anonymous reads are allowed.
Cookies, invalid or unsupported identities, foreign participant tokens and
unknown parameters return 502, never an anonymous downgrade. There is no Node
handler for this new path and no nginx map entry. A 502 here is a refusal, not
a promise of a successful legacy fallback.

Health exposes `participantCommentsServed` and `participantCommentsFallback`.
Run `conformance/participant-comments-run.sh` with the characterization stack's
unique project, ports and built images to record both participant-page calls,
their projected bytes, explicit deltas, HEAD behavior and credential refusals.

### Typed moderation statement list (off by default)

`GET /api/v3/comments/moderation?conversation_id=…&mod=0&limit=50&offset=0`
returns `{comments, pagination: {limit, offset, total, hasMore}}`. Rows contain
only `txt, tid, is_meta, velocity, mod, active, conversation_id`, in that order.
These are the moderation page's display and whole-row update inputs; pagination
totals supply its tab counts. No vote counts, participant IDs or report data
are included. The three status tabs request `mod=0`, `1` and `-1`. Numeric
query values follow Node's decimal integer-prefix parser: `1.5`, `01`, `+1`
and `1abc` mean 1. Nonnumeric values and duplicate numeric keys return Node's
400 `Bad Request\n`, including its headers. Limits clamp to 500 (nonpositive
means 50); omitted or negative offsets become zero. Large offsets retain
JavaScript's rounded integer value. Numeric moderation states outside the three
tabs hand back to Node. Other query keys, bodies and cookies remain outside
this route. HEAD is supported.

Only verified hybrid identities satisfying Node's site-moderator or configured
admin predicate may read. Activity, velocity and strict-moderation settings do
not hide matching rows. The query has Node's unordered LIMIT/OFFSET behavior.
A caller without this authority receives HTTP 403 with
`polis_err_comments_moderation_forbidden` in the standard error body. This is
an intentional difference from the overloaded Node endpoint, which silently
narrows unauthorized callers to the participant list for report/topic callers.
The typed route performs identity and authority reads before acquiring its
statement pool or counting comments. Invalid credentials also cannot read.

Enable only with `POLIS_API_MODERATION_COMMENTS_READS=1` and
`POLIS_API_MODERATION_COMMENTS_DATABASE_URL`; it has no nginx routing entry.
Identity uses a dedicated primary read-only pool and statement reads use a
second dedicated read-only pool (preferring `READ_ONLY_DATABASE_URL`). Each
has one connection, 15 ms acquisition and 50 ms statement limits; the request
has a 75 ms deadline. Neither shares participation pools or performs writes.
Hybrid verifier configuration is the same as the participant list above.
Unsupported requests or unavailable storage return 502; no successful Node
fallback exists at this new path. Health adds `moderationCommentsServed` and
`moderationCommentsFallback`; served includes typed refusals.

`conformance/moderation-comments-run.sh` records fresh generated conversations
against unchanged Node and compares the whole seven-field projected envelope,
without sorting rows. Every refusal and query probe compares Node and Rust
status, headers and body bytes, and reports equal, listed delta or unexplained.
Date is recorded but excluded from equality because it is generated per response;
successful projected bodies have their own Content-Length and ETag. The replay
requests identity encoding. Raw bodies, headers, projections and the reasons for
intentional differences are retained; unexplained differences fail the run.
Clients, schema and existing routing remain unchanged.

The moderation route requires `limit` and `mod`. Missing `limit` hands back
before any read because Node returns an unbounded array; missing `mod` hands
back because this route serves one moderation state per request. Omitted
`offset` defaults to zero. The replay lists both omission differences.

## Comment routing plans

The scores job publishes weights. The loader in `src/routing_weights/` keeps
them in memory for live replies and for the vote shadow's comparison. The
API draws with `polis-routing-draw` and never computes the scores.

For a listed live vote using `stored-weights/1`, admission can hold a plan
instead of loading ordinary priorities. After commit, the query for ordered,
eligible comment ids also reads `math_tick` and `last_vote_timestamp` from
`math_main` for that conversation and the served math label. The writer's
reads login needs SELECT on both columns. This adds no round trip. The same
check applies to a member, a first contact and a rejoin.

Both integers must match the result's facts and the same active plan must
still be available. A missing row, stale or busy cache, invalid record or
refused draw uses the ordinary lottery on the full list and the same random
unit. This includes lists longer than 40,000. If the ordinary read fails
after commit, the vote receipt stands and the next comment is degraded.

For this rule, `/health` reports loader and reply counts under
`postVotes.storedWeights`. Only a reply that includes a choice counts.
`stored` counts choices returned from the record. Ordinary choices count
under `math_update_moved` when either fact differs or the math row is
absent. Other reasons are `no_plan`, `lock_busy`, `stale_refresh`,
`invalid_digest_or_source`, `inactive_chain`, `different_rule_or_label`
and `draw_refused`.

- **Its own connection.** `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL` selects
  a login granted only `polis_routing_latest_reader`, which reads the view
  `math_routing_weights_latest`. Without this setting the loader stays off.
  It never falls back to another database setting. Its password comes
  from its own `POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE` (absent: the
  DSN's own password), never from `POLIS_API_DB_PASSWORD_FILE`. On every
  connect, before it listens, it asks whether its session can select from any
  relation in schema `public` but that view and `migrations`, which the
  migration runner lets every login read (by privilege; nothing is read;
  the session's search path is `pg_catalog` alone); if it can, it logs
  `routing_weights_login_too_wide` with the first such relation's name
  (`can_select`) and ends the session, holding nothing. A relation granted
  to `PUBLIC` counts, unless it belongs to an installed extension
  (`pg_stat_statements`, postgis): those are left out by the catalog's record
  of what the extension owns, never by name.
  One OS thread, one connection, shared with no pool a vote, a comment or a
  next-comment request uses; autocommit, TCP keepalives, a 5 s statement
  timeout.
- **Refresh.** On each connect the loader listens on
  `polis_routing_weights_v1` and reads the configured chains. It checks
  individual chains on notices and periodically checks metadata to catch
  missed notices. The verification deadline limits how long a cached plan
  can serve. A request never starts a refresh or waits for one.
- **Budget.** `POLIS_API_ROUTING_PLAN_CACHE_BYTES` (default 256 MiB): every
  held and retired plan, every chain's slot and every read's reservation is
  charged; one chain may take at most a quarter. A read reserves its rows at
  their largest and one plan's read at its peak (`MAX_READ_PEAK_BYTES`) and
  keeps both until its rows are gone, so a read in progress is charged too. A
  plan that finds no room beside the others' rows is read again alone.
- **Log lines** (JSON on standard error; internal ids and counts only):
  `routing_weights_starting` once, when the loader starts (the rule's digest,
  the env, how many conversations are listed and how many were found);
  `routing_weights_listening` once per connect, after `LISTEN` succeeded
  (application name, backend pid, channel, env, chains configured);
  `routing_weights_load` once per read (connect or notice; chains asked, with
  and without weights, installed, unchanged, refused, read again alone);
  `routing_weights_session_ended` for each session that failed (`reason`:
  `sqlstate_` and the server's code, `login_too_wide`, `connection` or
  `cache_budget`; how many in a row; the seconds until the next try); and
  `routing_weights_no_stored_weights` for each configured chain a read found
  no row for (zid, math label, rule digest, chain key), so a chain whose key
  never matches a stored row is visible.

Tests: `cargo test -p polis-api routing_weights` (no database), and with
`--features db-tests` and `POLIS_API_TEST_DATABASE_URL` the loader against a
database built by the release migrations, reading as a `polis_routing_latest_reader`
login. `stored_plan_loaded_draws_as_built` draws from committed stored plans
(`polis-routing-draw/tests/fixtures/stored-draws-1.json`), which the rule side
writes and checks. polis-api depends on the draw crate alone: `ci/local/polis-api.sh`
and `tests/no_rule_evaluation_crate.rs` refuse a build that reaches
`polis-routing-equation` or `polis-routing-plan`, and the script refuses a
polis-api source that calls the draw crate's hidden constructors (its README,
"The hidden items").

### Stored blocs preview

`GET /api/v3/delphi/blocs?report_id=…[&version=…]` serves a stored
`polis-blocs/1` document to holders of the report ID. It is disabled unless
`POLIS_API_DELPHI_BLOCS_READS=1`; enabling it also requires the separate
`POLIS_API_DELPHI_BLOCS_DATABASE_URL` and the topic-map shadow environment.
The nginx selector is `delphiBlocs`. No default selector or switch is enabled.

The dedicated read-only pool has two connections, 50 ms acquisition and 1 s
statement limits. Four admitted requests share a 3 s absolute deadline; four
candidate documents and their small metadata have a combined 4 MiB transfer
ceiling before client allocation. Responses are at most 1.5 MiB before
compression. Latest selection follows capture time; an exact historical digest
receives one of the four places. Assembly is off-runtime, paced and serialized
with topic-report assembly under one budget. Each route retains at most 64
forms / 16 MiB. Neither pool nor admission place is shared with participation.
Database CPU and I/O still require the full participation-under-load checks
before enablement.

The reader checks published producer, source, atom digest, capture time and
math tick, plus document schema, finite values, references, array shapes and
count sums. It performs no numerical selection or fitting. It calls
`pd_blocs_metadata`, never `pd_blocs_atom`, and never transfers the private
8 MiB capture. Create the dedicated login as a member of `polis_blocs_page_reader`
from migration 000060. It grants the columns used for report lookup, visibility,
activity counts and published results, plus EXECUTE on `pd_result_artifact_wire`,
`pd_blocs_metadata` and `pd_run_record`.

Current visibility is reread for every request, including conditional requests.
A hidden core removes the whole set, its sample classifications and introductory
examples. Hidden neighbours, text, topic points and vote columns disappear too.
Stored denominators describe the capture; `withheld_sets` makes this explicit.
Raw vote-row and submitted-comment counts determine activity freshness. Failed,
regressing or incomparable counts serve the document with unknown freshness,
without invented deltas. Counts and visibility participate in cache identity.
Postgres remains the record; cache eviction and process restart lose no result.

The page `/blocs_preview/<report id>` uses `client-topic-report`'s static build,
fonts and error reporter. It shows captured groups, sets of statements, aligned
named votes, a bounded sample, explicit empty states and dated versions. Individual
sample columns contain no participant keys; their joint-vote disclosure still
requires the launch decision before enabling access.
