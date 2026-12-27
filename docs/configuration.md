# Polis configuration

Most application settings are environment variables. Copy the repository-root `example.env` to `.env` and modify it for your launch path; example values are not universal runtime defaults. CDK context and explicit CLI/config arguments are separate configuration inputs.

The data export and vote import file formats, including the vote sign every file declares, are described in [export and import file formats](export-format.md).

The [environment read reference](configuration-env-reference.md) records all 233 named inputs and 680 read sites in the scoped API, Delphi, coordinator and CDK source, including file:line, fallback and secret status. The [deployment reference](deployment-configuration.md) connects those settings to all 153 P065 service entries and explains dynamic/SDK input limits.

</br>

## Overview

First things first, it helps to understand a bit how the system is set up.

| Component Name | Tech | Description |
|----------------|------|--------|
| [`server`][dir-server] | Node.js | The main server. Handles client web requests (page loads, vote activity, etc.) |
| [`client-participation`][dir-participation] | Javascript | The client code for end-users. |
| [`client-admin`][dir-admin] | Javascript | The client code for administrators. |
| [`client-report`][dir-report] | Node.js | The code for detailed analytics reports. |
| [client-participation-alpha](../client-participation-alpha) | Astro / React | Participation client with a Node server adapter; see [adapter configuration](../client-participation-alpha/astro.config.mjs#L15). |
| [delphi](../delphi) | Python | Narrative pipeline and the math engine (the `math-python` PostgreSQL poller, which replaced the retired Clojure `math` service); launch paths and defaults differ. |
| [coordinator-rs](../coordinator-rs) | Rust | Coordinator substrate and diagnostic/bridge tools; configuration alone does not grant publication authority. |

   [dir-server]: /server
   [dir-participation]: /client-participation
   [dir-admin]: /client-admin
   [dir-report]: /client-report

While this document will try to outline some of the more important configuration steps and options, you'll need to see
the individual READMEs for more detailed descriptions of how to configure these components.

## Environment variables and .env

> **Quickstart**
>
> Start with `example.env` for local development, then follow the selected profiles and service prerequisites. External integrations need their own configuration; copying the example does not establish working credentials.
>
> `cp example.env .env`

By default, `docker compose` will look for and use an `.env` file if one exists. However, any value present in your
environment or passed in on the command line will overwrite those in the file. Thus you should be able to set your
configuration values in whatever way suits your given scenario. (A plain text `.env` file is not always appropriate in
production deployments.)

Compose interpolation and container environment are separate layers: the server explicitly imports `${SERVER_ENV_FILE:-.env}` ([Compose:58](../docker-compose.yml#L58)), while other services map individual values. [Makefile:19](../Makefile#L19) selects overlays/profiles. A setting present in the host `.env` does not automatically reach every process.

If you are running these applications without Docker, just make sure that any environment variables you need are set in
the environment where the application is running.

If you are doing development on a url other than `localhost` or `localhost:5000`, you need to update the
**`API_DEV_HOSTNAME`** value to your development hostname:port, e.g. `myhost:8000` or `api.testserver.net`.
**`DEV_MODE`** should be `true`.

If you are deploying to a custom domain (not `pol.is`) then you need to update both the **`API_PROD_HOSTNAME`** and
**`DOMAIN_OVERRIDE`** values to your custom hostname (omitting `http(s)://` protocol).
**`DEV_MODE`** should be `false`.

### General Settings

- **`ADMIN_UIDS`** an array of user UIDs for site admins. These users will have moderator capabilities on all conversations hosted on the site.
- **`EMAIL_TRANSPORT_TYPES`** comma-separated list of email services to use (see [Email Transports](#email-transports) below)
- **`GIT_HASH`** Full lowercase source commit from `git rev-parse HEAD` (e.g. in `Makefile`), embedded with root `VERSION` at build time. The existing CI labels `test` and `characterization` are also accepted, explicitly reported with source `test-label`, unknown distance and development channel; they cannot assert stable provenance. Archive builds also accept `POLIS_BUILD_DISTANCE` for the first-parent distance from stable; omitted metadata is reported as `unknown`.
- **`MATH_ENV`** The math namespace the readers serve: `python` (the Python engine's rows, served in production), `prod` (rows the retired Clojure engine left behind; no longer updated), `dev`, `preprod` or an explicitly isolated namespace. The API reads it without a fallback ([config:128](../server/src/config.ts#L128)); Compose passes it to Delphi with fallback `prod` ([Compose:128](../docker-compose.yml#L128)); production sets it explicitly. It does not set the writer's label in `docker-compose.yml`: the `math-python` service writes `MATH_PYTHON_ENV` with fallback `python` ([Compose:191](../docker-compose.yml#L191)), so moving `MATH_ENV` moves only the readers. The standalone Python poller defaults to `dev` ([poller:234](../delphi/polismath/poller/service.py#L234)). The dev overlay runs `math-python` without a profile and has it write `MATH_ENV` unless `MATH_PYTHON_ENV` is set ([dev overlay:39](../docker-compose.dev.yml#L39)).
- **`SERVER_ENV_FILE`** The name of an environment file to be passed into the API Server container by docker compose. Defaults to `.env` if left blank. Used especially for building a `test` version of the project for end-to-end testing.
- **`SERVER_LOG_LEVEL`** Used by Winston.js in the API server. Common values are `debug`, `info`, `warn`, and `error`. The config module reads the raw value ([config:116](../server/src/config.ts#L116)); the logger then falls back to `warn` ([logger.ts:9](../server/src/utils/logger.ts#L9)).

### Database

- **`READ_ONLY_DATABASE_URL`** (optional) Database replica for reads.

#### Required when using the docker postgres service (optional)

- **`POSTGRES_DB`** database name (e.g. `polis-dev`)
- **`POSTGRES_HOST`** database hostname (e.g. `postgres` within Compose, `localhost` from the host). Keep the port separate when mapped to Delphi `DATABASE_HOST` ([Compose:136](../docker-compose.yml#L136)).
- **`POSTGRES_PASSWORD`** database password
- **`POSTGRES_PORT`** typically 5432
- **`POSTGRES_USER`** typically `postgres`. Any username will be used by the docker container to create a db user.

#### Required in all cases

- **`DATABASE_URL`** should be the combination of above values, `postgres://${POSTGRES_USER}:${POSTGRES_PASSWORD}@${POSTGRES_HOST}:${POSTGRES_PORT}/${POSTGRES_DB}` (URL-encode user/password components)
- **`POSTGRES_DOCKER`** Selects the local database profile through [Makefile:26](../Makefile#L26). Set it explicitly to `false` for an external database or `true` for the local profile; Make parses the configured value rather than applying an application default.

#### DynamoDB

- **`DYNAMODB_ENDPOINT`** (optional) DynamoDB endpoint. The server shared builder uses the AWS SDK endpoint when absent ([dynamoClient:41](../server/src/utils/dynamoClient.ts#L41)); Python constructors have distinct local fallbacks. Follow the [per-site reference](configuration-env-reference.md), especially when moving between host and container networking.

#### Connection budget

The participant-facing path — submitting a vote, submitting a comment, and
getting the next statement — must always answer promptly and must never wait on
or be rejected because of other work. Everything else (reports, data exports,
the math engine, the analysis service, imports, admin views) is capped so it can
never take the database connections that path needs. There is no read replica;
the isolation is the connection count per workload, not a separate host. Keep the
sum of the caps below comfortably under the database's `max_connections`.

The API server opens these pools per process ([pg-query.ts](../server/src/db/pg-query.ts)):

- **The participation pools**, a read-write pool and a read pool, used by the
  participation routes and nothing else: `POST /votes`, `POST /comments`,
  `GET /nextComment` and `GET /participationInit`, from their first middleware
  to the bookkeeping they schedule. Each route enters them first
  ([app.ts](../server/app.ts)), and every query made while serving it runs
  there, so no other work can hold the connections a vote needs. A
  participation query waits for a connection and is never refused under load.
  The read pool reads the replica when `READ_ONLY_DATABASE_URL` names one, as
  the read pool below does; otherwise the primary. They are created on the first
  participation request, so a process that serves none (the import worker) never
  opens them.
- **The read-write and read pools**, for everything else: the other requests a
  participant makes (the opinion map `GET /math/pca2`, the comment list,
  `GET /votes`, topic selection), admin views, report page tallies, imports.
  They have no acquire timeout and no statement timeout, on purpose: a
  participant's request that has to wait for a connection waits and is
  answered; it is never refused.
- **A results pool** for Delphi result reads (`RESULT_SNAPSHOT_POOL_MAX`, 8 in
  production), created only under the Postgres result backend. The topical
  routing of the next statement reads results on the participation read-write
  pool instead.
- **The report/export pool** and **the agent exchange pool** (2 connections,
  5 s acquire, 60 s statement), below.

The participation pools and the read-write and read pools are each `max` 12 in
production (2 in dev, 3 when a read replica is configured); the participation
pools can be set:

- **`PARTICIPATION_POOL_MAX`** maximum connections for the participation read-write pool. Default: as above (12 in production).
- **`PARTICIPATION_READ_POOL_MAX`** maximum connections for the participation read pool. Default: as above (12 in production). With no read replica it is a second pool on the primary, like the read pool.
- **`PARTICIPATION_ACQUIRE_TIMEOUT_MS`** how long a participation query waits for one of those connections. Default `60000`; `0` waits without limit. Only participation work holds these connections, each for milliseconds (a vote takes 4.6 ms at the median and 15.3 ms at p99 on a local stack), so no load of votes and comments comes near this: a wait this long, six times the participation client's 10 s request timeout, means the database has stopped answering, and the request then fails instead of joining a queue that grows without end. It is not a load-shedding bound; do not lower it to one. These pools have no statement timeout; the transactions that need one set it with `SET LOCAL`.

Reports, data exports and heavy admin reads run on a deliberately small pool of
their own, with their own, longer bounds:

- **`REPORT_EXPORT_POOL_MAX`** maximum connections for the report/export/heavy-admin-read pool. Default `1`: reports, exports and heavy admin reads run one at a time, and the rest wait up to the acquire timeout. Reports, the `/api/v3/dataExport` CSV routes ([report.ts](../server/src/report.ts)), the comment-clusters export, `conversationStats` and the moderator participant query run here; participant-facing reads never do.
- **`REPORT_EXPORT_ACQUIRE_TIMEOUT_MS`** how long a report/export waits for one of those connections before it is rejected. Default `30000`. When the pool is full a new report/export fails here (it degrades itself) rather than waiting on, or spilling into, a participant-facing connection.
- **`REPORT_EXPORT_STATEMENT_TIMEOUT_MS`** per-statement cap for that pool, applied as each connection is created. Default `300000` (five minutes), generous so today's largest exports still succeed. Streamed exports read their cursor in small batches, so this bounds a single runaway statement rather than a long stream. Raise it if a deployment has larger exports; lowering it can make a large report or export time out.

The other workloads cap themselves through their own pool settings, each a member of the budget:

- **Math engines** read `DATABASE_POOL_SIZE` (the Clojure engine's HikariCP pool, default 3; the Python engine's pool, default 5) and the Python engine also reads **`DATABASE_MAX_OVERFLOW`** (default 10), so one Python engine process uses at most 5 + 10 = 15 pooled connections plus one dedicated writer-lock connection. One process per shard.
- **`POLIS_JOBS_CONCURRENCY`** the queue daemon's worker count (default 1); each daemon uses two connections plus one per running job.
- **`POLIS_API_DB_POOL`** the typed read API server's pool (default 8), with **`POLIS_API_DB_ACQUIRE_TIMEOUT_MS`** (2000) and **`POLIS_API_DB_STATEMENT_TIMEOUT_MS`** (3000).
- **`POLIS_API_PCA_CACHE_ENTRIES`** maximum conversations retained in the per-process PCA cache, including their math and presentation bodies. Default `300`; blank uses the default and invalid values refuse startup. Accepts positive integers. `CACHE_MATH_RESULTS=false` keeps at most one conversation. The byte limit below also applies. Other route caches are unchanged.
- **`POLIS_API_PCA_CACHE_BYTES`** bounds retained PCA math and presentation bodies together (bytes; default `201326592`, or 192 MiB). Blank uses the default; invalid, negative or out-of-range values refuse startup. The cache evicts least-recently-used conversations until both its entry and byte limits hold. An oversized conversation is served without retaining it; an oversized presentation also drops its source. `0` retains no bodies: every request reads the full math row, parses and rebuilds it, including gzip. Very small budgets repeatedly rebuild larger conversations; cyclic polling of a set just above either bound can miss on every request. `/health.pcaCache` reports entries, accounted bytes, both limits, byte/entry eviction counts and oversized admissions. Accounting includes parsed object capacities, gzip bodies, allocation padding and entry metadata, counting shared math/presentation storage once; it is not process RSS. The default leaves 320 MiB of a 512 MiB container for transient builds, active responses, database buffers, allocator retention and other memory. Concurrent or exceptionally large requests can still exceed that headroom. Values above the container limit are accepted silently because configuration parsing does not inspect deployment limits; such an override can remove memory protection. Evictions change cache misses, not response encoding or headers.
- **`POLIS_API_POST_VOTES`** the live vote writer, `POST /api/v3/votes` in the main polis-api ([README](../queue-rs/polis-api/README.md), "Vote writer"). Unset, empty or `0` is off; `1` builds it; `observe` is accepted only by `polis-api-shadow`, which Compose pins to it; any other value refuses startup. nginx sends it votes only when `RUST_API_ROUTES` also names `postVotes`. Built, the live writer requires an explicit finite `TOPICAL_COMMENT_RATIO` in `[0, 1]` (at literal `0` it skips the `topic_agenda_selections` lookup; at any other valid value it hands votes with a saved topic agenda back to Node during admission and checks `SELECT` on `topic_agenda_selections (zid, pid)` at startup; observe mode still requires literal `0`), `SHOULD_USE_TRANSLATION_API=false`, `POLIS_JWT_ISSUER`, `POLIS_JWT_AUDIENCE`, the participant public key and `POLIS_API_POST_VOTES_DATABASE_URL`, and refuses startup without any of them. It reaches the main polis-api through the shared env file, as do its three further switches, each off unset, empty or `0`, on at `1`, a startup refusal at any other value, and each refused without `POLIS_API_POST_VOTES=1`: **`POLIS_API_POST_VOTES_IDENTITY_NO_WRITE`** (votes whose identity needs no row written: external-id tokens, and the refusals Node makes before writing), **`POLIS_API_POST_VOTES_FIRST_CONTACT`** (a first vote, which creates its participant; it also requires the identity switch and the participant signing key, `JWT_PRIVATE_KEY` or `JWT_PRIVATE_KEY_PATH`, the pair of the public key) and **`POLIS_API_POST_VOTES_WAIT`** (admission waits for the writer's own connections instead of handing the vote back to Node at once). Built, it checks before serving anything that each of its pools connects on its login and that the login holds the table rights its statements need, writing nothing; a pool that cannot connect or a missing right refuses startup, naming the pool and the right. `/health`'s `postVotes` then reports the three switches, `handBackTopicSelections`, the conversation list's mode and count, `startupCheck: "passed"` and `handedBackUnlisted`, and with `postVotes` selected the deploy check requires them to match the composed settings ([README](../queue-rs/polis-api/README.md), "Vote writer").
- **`POLIS_API_POST_VOTES_CONVERSATIONS`** the conversation codes where the live writer may write votes, read only when `POLIS_API_POST_VOTES=1` in the main polis-api. Unset or empty (the default), it permits no Rust vote writes. It takes individual codes only; no value answers every conversation. Otherwise a comma-separated list of conversation codes (ASCII letters and digits, at most 100 each, each named once), matched exactly, so another code of a listed conversation is not listed. Any other value (a space, an empty item, a repeated code, a word that is not a supported code) refuses startup with a message that names the setting and not its value. The list limits which votes Rust writes: the route still checks a session's revocation before writer admission, so once the route is on a revoked session is refused by Rust with its 401 for any conversation, listed or not; an otherwise eligible vote for a conversation not listed is handed back, marked, before the writer verifies its token or membership or takes any connection, and nginx gives it to Node. It reaches the main polis-api through the shared env file; `polis-api-shadow` never reads it.
- **`POLIS_API_POST_VOTES_DATABASE_URL`** the vote writer's primary, which every one of its pools (below) connects to. In the AWS deployment it is never in the env document: when the composed `POLIS_API_POST_VOTES` is exactly `1`, the web deploy's image override ([after_install.sh](../scripts/after_install.sh), `VOTE_WRITER_ENVIRONMENT`) gives it to the main polis-api, interpolated from the box's own `DATABASE_URL`, the login Node writes with, as [docker-compose.yml](../docker-compose.yml) gives it to `polis-api-shadow`. With the switch anything else the override says nothing more about polis-api than its image, so its composed configuration is unchanged. A local stack that turns the writer on sets it in `.env`.
- **`POLIS_API_WRITER_PRIORITIES_CACHE_BYTES`** bounds the vote writer's cache of comment priority maps (bytes; read only when a writer is built). Unset or empty, 256 MiB; anything but a positive integer refuses startup. Each map is charged 32 times its stored text plus 4 KiB; during admission an over-budget map hands the vote back before dispatch. While the cache remembers that generation, it skips rereading the document for 30 seconds. A new generation can be read immediately. If next-comment selection fails after the vote commits, the writer returns a degraded success receipt and the vote is never replayed. The same image override sets `134217728` (128 MiB) for the main polis-api with the writer on, and Compose sets the same for `polis-api-shadow`: in polis-api's 512 MiB, beside the PCA cache's 192 MiB, that leaves 192 MiB, the headroom the shadow's 384 MiB leaves beside its 128 MiB and its 64 MiB routing plan cache ([test_vote_writer_compose.py](../scripts/tests/test_vote_writer_compose.py) checks it). Raising `POLIS_API_PCA_CACHE_BYTES` takes from that headroom.
- **`POLIS_API_DELPHI_ENTITLEMENT_WRITES`** (default off; `1` is on) builds the Polis 2 permission route, `/api/v3/delphi/entitlements` (`GET` lists, `POST` gives, `DELETE` removes rows of `delphi_entitlements`, for a uid or an email; `GET ?caller=me` tells any signed-in account whether it is a site administrator), for site administrators: a caller whose OIDC access token verifies (`POLIS_API_READ_JWKS_FILE`, `AUTH_ISSUER`, `AUTH_AUDIENCE`, all required when the switch is on) and whose account is in `ADMIN_UIDS`. nginx sends the path to polis-api only when `RUST_API_ROUTES` also names `delphiEntitlements`; the deploy check refuses one without the other. Off, or selected while the handler is not built, the path is answered by Node's 404. Each give and removal writes one structured log line (`event=delphi_entitlement`). `/health` lists the switch among `routing.enabledSwitches`.
- **`POLIS_API_DELPHI_ENTITLEMENT_DATABASE_URL`** that route's login. Default in Compose: the box's own `DATABASE_URL`, the primary, never the read replica, so a change is seen at once. Three pools of one connection each (identity and list read only, 25 ms acquire and 100 ms statements; the write pool 50 ms acquire and 200 ms statements), at most 4 requests in flight (the rest answered 503), a 500 ms deadline per request. They share nothing with the participation path.
- **`POLIS_API_DELPHI_NARRATIVE_KEY_WRITES`** (default off; `1` is on) builds the narrative key routes, `/api/v3/delphi/narrative/keys` (`POST` adds a model API key sealed on the owner's machine, `GET` lists the caller's own keys, `DELETE` revokes one), for signed-in accounts (a verified OIDC access token, `POLIS_API_READ_JWKS_FILE` required); adding also needs `ADMIN_UIDS` or a Polis 2 permission row. Only ciphertext is stored (`narrative_credentials`, migration 000054), never read back, and set to NULL on revoke; an account holds at most five keys that are not revoked. Off, the path is handed back. No nginx selector exists for it yet, so nothing reaches it in any deployment. Each add and revoke writes one log line (`event=narrative_key`) with the account number and an outcome code, never a key, body or header.
- **`POLIS_API_READ_JWKS_FILE`** the identity tenant's public signing keys (a JWKS file of at most 64 KiB) that polis-api verifies a signed-in account's OIDC access token with, with `AUTH_ISSUER` and `AUTH_AUDIENCE`. Required by `POLIS_API_DELPHI_ENTITLEMENT_WRITES`, `POLIS_API_DELPHI_NARRATIVE_KEY_WRITES` and `POLIS_API_TREEVITE_CODE_WRITES`; when it is set, every other Rust route that is on also recognises signed-in accounts (the report topic map, for example, then gives a conversation's moderators the map as stored). In the AWS deployment the web deploy sets it for the main polis-api alone: when one of those three switches is `1`, it fetches the keys from `JWKS_URI` (HTTPS only, 10 s a try, at most 64 KiB, 1 to 32 keys polis-api can load, each with its own key id; `AUTH_ISSUER` and `AUTH_AUDIENCE` must be set), writes them beside `.env` and mounts them read-only at `/etc/polis/read-jwks.json`; it tries three times; if every try fails it keeps the keys an earlier deploy wrote on that box, and a box with none fails the deploy before any service is replaced. The keys are a snapshot: after the tenant rotates in a new key or revokes one, run a web deploy, because until then polis-api does not recognise tokens signed by the new key and still accepts the revoked one. Do not put it in the shared env file there: `polis-api-shadow-reads` blanks it, and the deploy refuses a composed read shadow that names one.
- **`POLIS_API_NARRATIVE_DATABASE_URL`** (required when the key routes are on) those routes' own login, which must act as the role `polis_narrative_api` (for example `ALTER ROLE <login> SET role = 'polis_narrative_api'`); startup refuses any other. A pool of two connections (50 ms acquire, 500 ms statements, lock waits 100 ms), at most two requests in the routes at once, a 2 s deadline; a full pool, a slow database or the deadline is answered 503 at once. It shares nothing with the participation path.
- **`POLIS_API_DELPHI_NARRATIVE_AUTH_DATABASE_URL`** the login the key routes resolve the signed-in account with (one connection, 100 ms statements); `READ_ONLY_DATABASE_URL`, then `DATABASE_URL`, when unset.
- **`POLIS_API_DELPHI_NARRATIVE_SEALING_KEYS`** (required when the key routes are on) the sealing keys this site accepts, comma-separated, as the CLI's envelope names them (`sealing_key_ref`: a KMS key id or ARN, or a local key's name). A key sealed to any other is refused (`polis_err_narrative_keys_unknown_sealing_key`).
- **`POLIS_API_DELPHI_TOPIC_MAP_DATABASE_URL`** the report topic map route's login (`GET /api/v3/delphi/topicMap`; it reads nothing unless `POLIS_API_DELPHI_TOPIC_MAP_READS=1`). Default in Compose: the box's own `DATABASE_URL`, the login that applied the migrations, which can read what the route reads (`reports`, `comments`, and the result store's views and functions through its membership in the role that owns them). Set the key to a dedicated login to override it; that is the stricter choice, since the application login can also read and write everything else the server can, while a dedicated login can be granted only what the route reads. Either way the route's sessions are read only, on its own pool of 2 connections (50 ms acquire, 2 s statement timeout), with at most 4 requests in the process at once and the rest answered 503 at once. A request with a bearer token reads who it is on a 1-connection pool (50 ms acquire, 100 ms statements) from **`POLIS_API_DELPHI_TOPIC_MAP_AUTH_DATABASE_URL`**, else `READ_ONLY_DATABASE_URL`, else `DATABASE_URL`. So the route adds at most 3 connections per API server, on whichever login it is given.
- **`POLIS_API_COMMENTS_DATABASE_URL`** the comment list route's login (`GET /api/v3/comments`; it reads nothing unless `POLIS_API_COMMENT_READS=1`, and startup refuses that switch without this key). Default in Compose: the box's own `DATABASE_URL`, the primary that Node reads the comment list from; set the key to a dedicated login to override it. The rows are read on the route's own read-only pool of 2 connections and the totals and moderator checks on a 1-connection pool from `READ_ONLY_DATABASE_URL` when that is set, else this login (100 ms acquire, 1 s statement timeout each). A request that cannot get a connection in time is handed back to Node, never refused.
- **`POLIS_API_DELPHI_TOPIC_MAP_READS`** (default off; `1` is on) switches on the report topic map route. It reads stored maps from the Postgres result store only, from one or both of two envs, and starts in one of two modes:
  - **Served and shadow.** When the served Delphi's results are in Postgres (`DELPHI_RESULT_BACKEND=postgres`, with `DELPHI_RESULT_ENV` set), the route reads that env, under `DELPHI_RESULT_SCOPE` (default `delphi`), and, when **`POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV`** names one, the shadow's env too. A request naming no `source` reads the served env, then the shadow's when the served env has nothing stored; `source=served` or `source=shadow` reads that side alone.
  - **Shadow alone.** When the served Delphi's results are in DynamoDB (`DELPHI_RESULT_BACKEND` unset, empty or `dynamodb`, the default), the route reads only the env that `POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV` names and never `DELPHI_RESULT_ENV`, so switching it on changes nothing for Node or the regular Delphi service, which read the same two keys. The served side then has nothing stored: a request naming no `source` answers from the shadow's runs (or, when the shadow has nothing either, the served side's "no run" answer), `source=shadow`, `job_id` and `selection` work as in the first mode, the job list lists the shadow's runs only, and `source=served` answers that no run is stored (a `job_id` with `source=served`: no such job).
  
  `POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV` must start `shadow-` and differ from `DELPHI_RESULT_ENV`. Startup refuses when neither mode is configured (no served env in Postgres and no shadow env; the message names both ways), when `DELPHI_RESULT_BACKEND=postgres` has no `DELPHI_RESULT_ENV`, and when `DELPHI_RESULT_BACKEND` is any value other than `postgres`, `dynamodb` or empty. `/health` lists the switch among `routing.enabledSwitches` in either mode.
- **`POLIS_API_DELPHI_TOPIC_REPORT_READS`** (default off) enables `GET /api/v3/delphi/topicReport` on `1`. Add `delphiTopicReport` to `RUST_API_ROUTES` in the same deploy. ValidateService checks the pair. Set `POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV` to the report worker’s shadow environment. The route reads published numbers and matching text through its own read-only pool (at most two connections, 50 ms acquire, 1 s statement timeout). See [Topic reports](#topic-reports) for its dedicated login.
- The import worker reuses the API server's read-write and read pools (never the participation pools), so it carries those pools' per-process budget; it scales to a small number of tasks on queue depth.

Production total against its single primary (no read replica; the RDS
instance uses the default parameter group, so `max_connections` is RDS's
default for a db.t3.large, its memory divided by 9531392, about 900;
`SHOW max_connections` gives the exact value). One API server's pools hold at
most 12 + 12 (participation) + 12 + 12 (read-write, read) + 1 (report/export)
+ 2 (agent exchange) = 51 connections, up from 27 before the participation
pools, plus 8 for the results pool under the Postgres result backend only
(59, up from 35). Idle connections close after 10 s, so these are ceilings,
not the usual count. The fleet as deployed runs 2 API servers (the web group's
desired and minimum count), so the API servers reach at most 102 (118 with the
results pool), and with ~16 for the Python math engine on the analysis box the
total is about 120-135, well under `max_connections` and the connection alarm
at 500. The import worker (0 tasks normally, at most 5 on queue depth) opens
only the read-write, read and report/export pools, up to 25 each. If the web
group scales out, each further server adds at most 51-59; size
`max_connections`, the alarm and any per-login limits against the sum of all
the caps above.

The live vote writer, when `POLIS_API_POST_VOTES=1`, opens pools of its own
in the main polis-api on each web box, all on the primary through
`POLIS_API_POST_VOTES_DATABASE_URL` (the same login as Node's pools), opened
on demand and shared with nothing else
([post_votes.rs](../queue-rs/polis-api/src/post_votes.rs)): the vote append
pool 4, the notification lane 2, admission reads 2; with
`POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1` identity reads 2; with
`POLIS_API_POST_VOTES_FIRST_CONTACT=1` the first contact's pool 2 and its
commit look 2. That is at most 14 per web box (8 with neither of those two
switches), so the two API servers' 102-118 become at most 130-146 and every
further web box adds 14 more beside its 51-59. polis-api's other pools (its
common pool, `POLIS_API_DB_POOL`, and each Rust route's own) and the shadow
services' pools are not counted in this section.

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

### Docker Concerns

- **`TAG`** selects Compose image tags; defaults to `dev` at [Compose:242](../docker-compose.yml#L242). Project naming is configured separately.
- **`COMPOSE_PROJECT_NAME`** Used by docker compose to label containers and volumes. Useful in development if you are (re)-building and deleting groups of docker assets.

### Ports

- **`API_SERVER_PORT`** typically 5000. Used internally within a docker network and/or behind a proxy. The exact fallback order is `API_SERVER_PORT`, then `PORT`, then `5000` ([config:10](../server/src/config.ts#L10)).
- **`HTTP_PORT`** typically 80. Port exposed by Nginx reverse proxy.
- **`HTTPS_PORT`** typically 443. Port exposed by Nginx reverse proxy.
- **`STATIC_FILES_PORT`** typically 8080. Used internally within a docker network and/or behind a proxy.
- **`STATIC_FILES_ADMIN_PORT`** same as **`STATIC_FILES_PORT`** unless you are hosting client-admin separately from file-server. Useful in local development.
- **`STATIC_FILES_PARTICIPATION_PORT`** same as **`STATIC_FILES_PORT`** unless you are hosting client-participation separately from file-server. Useful in local development. Both admin/participation paths ultimately fall back to `8080` ([config:147](../server/src/config.ts#L147)).

### Email Addresses

- **`ADMIN_EMAIL_DATA_EXPORT`** email address from which data export emails are sent.
- **`ADMIN_EMAIL_EMAIL_TEST`** email address to receive backup email system test.
- **`ADMIN_EMAILS`** array of email addresses to receive team notifications.
- **`POLIS_FROM_ADDRESS`** email address from which other emails are sent.

### Boolean Flags

(All can be left blank, or `false`)

- **`CACHE_MATH_RESULTS`** Set this to `true` to instruct the API server to use LRU caching for results from the math service. Default is `true` if left blank.
- **`DATABASE_SSL`** Set this to `true` for some production environments. Default is `false`.
- **`DEV_MODE`** Set this to `true` in development and `false` otherwise. Used by API Server to make a variety of assumptions about HTTPS, logging, notifications, etc.
- **`SERVER_LOG_TO_FILE`** Set this to `true` to tell Winston.js to also write log files to server/logs/. Defaults to `false`. *Note that if using docker compose, server/logs is mounted as a persistent volume.*
- **`SHOULD_USE_TRANSLATION_API`** Set this to `true` if using Google translation service. See [Enabling Comment Translation](#enabling-comment-translation) below.
- **`USE_NETWORK_HOST`** Set this to `true` if using server within an internal network (e.g. AWS) such that SSL is not required.

### URL/Hostname Settings

- **`API_DEV_HOSTNAME`** defaults to `localhost:5000` in [config:5](../server/src/config.ts#L5); set it to the development hostname and port you actually use.
- **`API_PROD_HOSTNAME`** the hostname of your site (e.g. `pol.is`, or `example.com`). Should match **`DOMAIN_OVERRIDE`**. (In the future these two options may be combined into one.)
- **`DOMAIN_OVERRIDE`** the hostname of your site. Should match **`API_PROD_HOSTNAME`**.
- **`EMBED_SERVICE_HOSTNAME`** is a legacy participation build input with fallback `pol.is` ([webpack:86](../client-participation/webpack.config.js#L86)); set it for the target environment. Alpha uses separate `PUBLIC_SERVICE_URL` / `INTERNAL_SERVICE_URL` inputs ([net.ts:13](../client-participation-alpha/src/lib/net.ts#L13)).
- **`SERVICE_URL`** used by client-report to make API calls. Only necessary if client-report is hosted separately from the API service. Can be left blank.
- **`STATIC_FILES_HOST`** Used by the API service to fetch static assets (the compiled client applications) from a static file server. Within the docker compose setup this is `file-server`, but could be an external hostname, such as a CDN or S3 bucket.

### Authentication

- **`AUTH_ISSUER`** The OIDC tenant domain URL for standard user authentication (e.g. `https://your-tenant.auth0.com/`).
- **`AUTH_AUDIENCE`** The API identifier/audience for OIDC (e.g. `users` or `https://your-api.com`).
- **`AUTH_CLIENT_ID`** The OIDC SPA client ID for your application.
- **`JWKS_URI`** The JWKS URI for your OIDC tenant (e.g. `https://your-tenant.auth0.com/.well-known/jwks.json`).
- **`POLIS_JWT_ISSUER`** The issuer for in-house JWTs (XID and anonymous participants). Defaults to `https://pol.is/`.
- **`POLIS_JWT_AUDIENCE`** The audience for in-house JWTs. Defaults to `participants`.
- **`JWT_PRIVATE_KEY_PATH`** Path to the RSA private key for signing in-house JWTs.
- **`JWT_PUBLIC_KEY_PATH`** Path to the RSA public key for validating in-house JWTs.
- **`JWT_PRIVATE_KEY`** Base64-encoded RSA private key (alternative to file path).
- **`JWT_PUBLIC_KEY`** Base64-encoded RSA public key (alternative to file path).
- **`OIDC_CACHE_KEY_PREFIX`** Legacy participation cache-key prefix, default `oidc.user` ([webpack:88](../client-participation/webpack.config.js#L88)); Compose maps it to Alpha `PUBLIC_OIDC_CACHE_KEY_PREFIX` ([Compose:47](../docker-compose.yml#L47)).
- **`OIDC_CACHE_KEY_ID_TOKEN_SUFFIX`** The suffix for the OIDC cache key. Defaults to `@@user@@`.

### Polis 2 permission

Starting Polis 2 work (a Delphi pipeline run, a narrative batch, a collective statement, the legacy narrative, or a vote CSV import) needs an account that may use Polis 2, and then the conversation's owner or a site administrator ([generationOwner.ts](../server/src/routes/delphi/generationOwner.ts)). Whether the account may use Polis 2 is answered in one place, [entitlement.ts](../server/src/routes/delphi/entitlement.ts), and `GET /api/v3/delphi/me` gives the signed-in caller the same answer as `{"delphi_entitled": true}` or `{"delphi_entitled": false}`.

- **`POLIS_DELPHI_ENTITLEMENT`** Where that answer comes from. Read at startup by [config](../server/src/config.ts) as `delphiEntitlement`; any value other than the three below stops the server.
  - `claim` (the default, also when unset or blank): the access token's `${AUTH_NAMESPACE}delphi_enabled` claim, set by the identity provider. The database is never read for this.
  - `claim_or_db`: the claim, or else a row for the account in the `delphi_entitlements` table (migration `000048`).
  - `db`: a row in `delphi_entitlements` only; the claim is not consulted.

  With `db`, each of those requests makes one read of `delphi_entitlements` by primary key on the server's ordinary read-write pool; `claim_or_db` does so only without a truthy claim. Participant votes, comments and the next comment never make this read. The vote CSV import (`POST /api/v3/votes-bulk`) follows this setting too, before its unchanged conversation-owner and CSV checks. A failed permission read answers the import's existing 500 error and starts nothing. With the setting absent, its claim truthiness, status codes and response bodies are unchanged.

  Rows are given with `polis delphi access grant <email or uid>`, removed with `polis delphi access revoke <email or uid>` and listed with `polis delphi access list`, by a site administrator (the CLI has these commands only after `polis auth login` or `polis auth status` as one), through the Rust route below (`POLIS_API_DELPHI_ENTITLEMENT_WRITES`).

The Rust narrative-key creation route already requires a permission row or a site administrator, independently of this Node setting. Listing and revoking one's own keys require only sign-in, so losing permission cannot prevent removing a key. Rust permission management requires `ADMIN_UIDS`; neither a row nor a legacy claim makes someone a site administrator. These rules are unchanged.

#### Read-only verification after selecting rows

Before selecting `db`, give rows to every existing holder and site administrator. After deployment, use two **existing, mapped, non-administrator** verification accounts with deliberately different evidence:

| Account | Access-token claim | Permission row | `/api/v3/delphi/me` with `db` |
|---|---|---|---|
| Row only | absent or false | present | `true` |
| Claim only | true | absent | `false` |

Both assertions are required. The first rejects claim-only behavior; the second rejects both claim-only and claim-or-row behavior. Accounts with both, or with neither, cannot prove the switch. Do not revoke a current holder to create this check. If suitable verification accounts and valid tokens are unavailable, the switch remains unverified; preparing them is a separate authorized action.

Record the deployed version and effective source on **every serving replica**, not just the desired deployment settings. In the deployment's Compose directory, these commands only read running containers (the source must print `db` for each Node server):

```sh
docker compose ps -q server | while IFS= read -r container; do
  docker inspect --format '{{.Id}} {{.Image}}' "$container"
  docker exec "$container" node -e 'console.log("POLIS_DELPHI_ENTITLEMENT=" + ((process.env.POLIS_DELPHI_ENTITLEMENT || "").trim() || "claim"))'
done
docker compose ps -q polis-api | while IFS= read -r container; do
  docker inspect --format '{{.Id}} {{.Image}}' "$container"
done
```

Run the following with `BASE_URL` set to the site's HTTPS origin and `AUTH_NAMESPACE` to its claim namespace. `ROW_TOKEN_FILE`, `CLAIM_TOKEN_FILE` and `ADMIN_TOKEN_FILE` name private files outside the checkout containing existing access tokens for the two verification accounts and a site administrator. Keep tokens and account identifiers out of shared output. This performs GET requests only, does not grant or revoke anything, and never starts an import or narrative. Repeat through each serving replica using the deployment's normal authenticated routing; a load-balanced response alone does not establish that every replica has switched.

```sh
python3 - <<'PYTHON'
import base64
import json
import os
from pathlib import Path
from urllib.request import Request, urlopen

base = os.environ["BASE_URL"].rstrip("/")
assert base.startswith("https://"), "Use the site's HTTPS origin"
namespace = os.environ["AUTH_NAMESPACE"]
tokens = {name: Path(os.environ[name + "_TOKEN_FILE"]).read_text().strip()
          for name in ("ROW", "CLAIM", "ADMIN")}

def get(path, token=None):
    headers = {"Cache-Control": "no-cache"}
    if token:
        headers["Authorization"] = "Bearer " + token
    with urlopen(Request(base + path, headers=headers), timeout=15) as response:
        assert response.status == 200
        return json.load(response)

# Inspect only the claim shape locally; the API verifies the token's
# signature, issuer and audience. Never print the payload or token.
def claim(token):
    part = token.split(".")[1]
    payload = json.loads(base64.urlsafe_b64decode(part + "=" * (-len(part) % 4)))
    return payload.get(namespace + "delphi_enabled", False)

assert claim(tokens["ROW"]) is False, "Row-only token must lack the claim or carry false"
assert claim(tokens["CLAIM"]) is True, "Claim-only token must carry true"
assert get("/api/v3/delphi/entitlements?caller=me", tokens["ADMIN"]) == {"site_admin": True}
uids = {}
for name in ("ROW", "CLAIM"):
    assert get("/api/v3/delphi/entitlements?caller=me", tokens[name]) == {"site_admin": False}
    uids[name] = get("/api/v3/users", tokens[name])["uid"]
assert uids["ROW"] != uids["CLAIM"]

def verify_rows():
    listed = get("/api/v3/delphi/entitlements", tokens["ADMIN"])
    assert listed["truncated"] is False, "A truncated list cannot prove absence"
    held = {row["uid"] for row in listed["rows"]}
    assert uids["ROW"] in held and uids["CLAIM"] not in held, "Verification rows do not match"

print("version:", json.dumps(get("/api/v3/version"), sort_keys=True))
verify_rows()
assert get("/api/v3/delphi/me", tokens["ROW"]) == {"delphi_entitled": True}
assert get("/api/v3/delphi/me", tokens["CLAIM"]) == {"delphi_entitled": False}
verify_rows()
print("PASS: row without claim = true; claim without row = false")
PYTHON
```

The route tests cover the same conflicting evidence on every Node permission reader, including vote import, and signed claims on the Rust permission/key routes. The read-only production check above proves the deployed Node permission answer; it does not claim to exercise a production import or key write.

### Operations pages

The admin console can show read-only, aggregate operations pages at `/ops` (served by `/api/v3/ops/*`). They are off by default.

- **`OPS_ENABLED`** Set to `true` (or `1`, `yes`, `on`) to switch the pages on. Unset or anything else: every `/api/v3/ops` path answers 404, the server does not serve `/ops`, and the admin console shows no link. Read at [config](../server/src/config.ts) as `opsEnabled`. When it is on, the server also needs `AUTH_NAMESPACE`, `AUTH_AUDIENCE` and `AUTH_ISSUER`; if any is missing it logs one `ops_disabled` error at start-up and keeps the pages off.
- **`OPS_EMAIL_DOMAINS`** Who may open the pages; read only when `OPS_ENABLED=true`. A comma-separated list; entries are trimmed and lower-cased, and empty entries are ignored. Each entry is one of:
  - a **domain**, e.g. `example.org`: the verified email's domain part equals it exactly (`evilexample.org`, `sub.example.org` and `example.org.example.com` do not match), **and** the login carries Google's `hd` (hosted domain) equal to that domain. Only Google Workspace accounts of the domain have `hd`, so a consumer Google account once created on a domain address is refused. A deployment whose domain is not on Google Workspace has no `hd` and must list people by address;
  - an **address**, e.g. `someone@example.org`: the verified email equals it exactly; no `hd` is required (an `hd`, if present, must still equal the email's domain);
  - either form prefixed with **`!`**, e.g. `!former@example.org`: a deny entry. A deny match wins over every allow entry.

  Examples: `OPS_EMAIL_DOMAINS=example.org` (everyone at one domain); `OPS_EMAIL_DOMAINS=example.org,collaborator@example.com` (plus one outside address); `OPS_EMAIL_DOMAINS=example.org,!former@example.org` (everyone at the domain except one person). With `OPS_ENABLED=true`, a list with no allow entry or a malformed entry (a `*`, whitespace inside an entry, more than one `@`, a leading `@`, a domain without a dot, any character outside printable ASCII) is logged once at start-up as an `ops_disabled` error naming the entry, and the pages stay off (404). The rest of the API is unaffected. An allow entry on `polis.test` is refused the same way unless `DEV_MODE=true`.

A request is let through only when, in this order: `OPS_ENABLED=true`; it carries an OIDC access token that passes the server's issuer, audience and signature checks (participant, XID and anonymous tokens do not); the token's `${AUTH_NAMESPACE}connection_strategy` claim is `google-oauth2`; `${AUTH_NAMESPACE}email_verified` is `true`; `${AUTH_NAMESPACE}email` is printable ASCII and matches `OPS_EMAIL_DOMAINS` with no deny entry matching; and `${AUTH_NAMESPACE}hd` equals the email's domain (required when the email is admitted by a domain entry, optional for an address entry). The identity provider must add the `connection_strategy` claim (and `hd` when the login has one); until it does, every request is refused. Refusals answer 403 `polis_err_ops_forbidden`. Refused page reads with a token are logged as `ops_access` lines with the reason; other refusals (mostly the admin console's `whoami` check for logins without access) are counted and summarised in at most one `ops_refused` info line per minute per process. An ops request does not create or update any user record.

What the pages read, all from the server process (nothing is read while nobody has a page open, and each panel is cached for at least 60 s and shared by every viewer):

- **Activity now** and **Activity over time**: platform-wide counts from `votes` and `comments`, on the `votes(created)` and `comments(modified)` indexes, per hour (48 h), per day (90 d), and conversations started per month (one pass over `conversations`).
- **What people are talking about** and **What consensus they found**: the most active conversations of the last 7 days with their topic, Delphi topic names (DynamoDB `Delphi_CommentClustersLLMTopicNames`), and the common-ground and group-distinctive statements from the published math (`math_main`, label `python`), with statement text only for statements visible to participants.
- **Database**: Postgres statistics views (`pg_stat_activity` without query text, user or client address; `pg_stat_user_tables`; `pg_stat_database`). The `pg_read_all_stats` role is optional: without it, sessions of other database roles are still counted but their state shows as "not visible (counts only)". (On RDS the master user has it.)
- **Where visitors come from**: the Simple Analytics Stats API (below).
- **Math engine**, **Serving**, **Boxes and deploys** and **Cost**, and the RDS panel of **Database**: AWS reads, only with `OPS_DATA_SOURCE=aws` (below). The Postgres parts of Math engine and Serving (the math poller's single-writer lock in `pg_locks`, publications in `math_ticks`, and how far live conversations' `math_main.last_vote_timestamp` is behind their newest vote, on the `votes(created)` index) run either way.

Every database read runs in a `READ ONLY` transaction with a 3 s statement timeout, one at a time per server process, with a client-side timeout so a lost connection cannot hold the pages' one connection.

- **`OPS_MIN_VOTERS_FOR_TEXT`** The topics and consensus pages show a conversation's topic, its Delphi topic names and statement text only when it had at least this many distinct voters in the last 7 days; below that it is counted, never named. A whole number, at least 1. Default `20`. Any other value is logged once as an `ops_config_invalid` error and `20` is used, so a typo cannot lower it. Read at [config](../server/src/config.ts) as `opsMinVotersForText`.
- **`SIMPLE_ANALYTICS_API_KEY`** A Simple Analytics API key (Simple Analytics account settings) for the "Where visitors come from" page, which shows pageviews of the participation, admin and report apps by country and by referring site over the last 30 days. Sent only as the `Api-Key` header to `simpleanalytics.com`, never logged or returned. Unset (the default): the page says so and reads nothing.
- **`SIMPLE_ANALYTICS_HOSTNAME`** The site name the apps report under in Simple Analytics. Default `pol.is`. The three apps share it and are told apart by the paths the server serves each one on.
- **`OPS_DATA_SOURCE`** Set to `aws` to let the system pages read AWS: CloudWatch Logs (`FilterLogEvents` on the `delphi` and `server` streams of `AWS_LOG_GROUP_NAME`: the math poller's readiness, capacity and lock lines, publications per minute, memory-admission and failure lines, and the server's math refusal lines, all counted or checked against the poller's closed schema), CloudWatch metrics and alarms (`GetMetricData`, `ListMetrics`, `DescribeAlarms` for names starting `Polis-`), Auto Scaling (`DescribeAutoScalingGroups`), CodeDeploy (`ListDeployments`, `BatchGetDeployments` for `PolisApplication`/`PolisDeploymentGroup`) and, with `OPS_COST_EXPLORER`, Cost Explorer. Unset or anything else (the default): those panels are left out, each page says why, and nothing is requested from AWS. Read at [config](../server/src/config.ts) as `opsDataSource`. The reads always use the EC2 instance role through the instance metadata service, never `AWS_ACCESS_KEY_ID`, so the role must carry the read actions above (logs reads are already in its managed policies; the rest are one CDK statement behind `-c enableOpsDashboards=true`). Until it does, each affected panel shows "not permitted" and the rest of the page still works. Every request has a 5 s timeout and every panel a 12 s deadline, after which its remaining requests are aborted; a 24-hour log count whose scan hit its page limit is marked partial; a failure is shown as a short reason code, never AWS error text. The log group is `AWS_LOG_GROUP_NAME` (written by the deploy hook); with it unset or `docker`, the log panels are left out. The RDS panel reads the instance whose endpoint `DATABASE_URL` names, and is left out when that is not an RDS endpoint. The load balancer panel reads only the stack's load balancer (the `Lb` construct, named `<stack>-Lb…`). The AWS SDK clients are loaded on the first AWS read, so a server with these pages off loads none of them.
- **`OPS_COST_EXPLORER`** Set to `1` (or `true`) to show the Cost page: daily unblended cost by service for this AWS account over the last 30 days, and month to date against last month. Off by default because every Cost Explorer request is billed ($0.01). Read only when `OPS_DATA_SOURCE=aws`; each server process makes at most one read per 12 hours, failed or not, and only while someone has the page open. A read is one request, or two when Cost Explorer pages its answer, so the bound is two billed requests per web process per 12 hours. The request's end date is tomorrow (exclusive), so today's partial day is included. Needs `ce:GetCostAndUsage` on the instance role. Read at [config](../server/src/config.ts) as `opsCostExplorer`.

### Polis 2 sign-up (admin console)

- **`POLIS2_SIGNUP_URL`** The address the admin console's Polis 2 sign-up screen links to (opened in a new tab). Default unset. It is a build input of the admin bundle, like `AUTH_ISSUER` and `AUTH_CLIENT_ID`: [webpack](../client-admin/webpack.config.js) fixes it into the bundle, and Compose passes it to the file-server build ([Compose](../docker-compose.yml), [file-server Dockerfile](../file-server/Dockerfile)), so changing it means rebuilding the static assets. Only an `http` or `https` address counts; unset, empty or anything else is treated as unset. While it is unset the admin console shows no Polis 2 item in its navigation and `/account/polis2` behaves as any unknown admin path. The screen also needs its texts in [the strings module](../client-admin/src/strings/polis2Signup.js); while they are empty it is not shown either. Read in [polis2Signup.js](../client-admin/src/util/polis2Signup.js).
- **`POLIS2_SIGNUP_PATH`** The path of that screen, `/account/polis2`, for the report bundle, which is a separate build and cannot see the admin console's address or texts. Default unset. A build input of the report bundle, passed the same way ([webpack](../client-report/webpack.common.js), [Compose](../docker-compose.yml), [file-server Dockerfile](../file-server/Dockerfile)). Set it only where the screen is on, that is where `POLIS2_SIGNUP_URL` is set and the screen's texts are written; otherwise the link leads to a page that is not there. Only a path on the same site counts (it starts with one `/`); unset, empty or anything else is treated as unset. With it set, an account without Polis 2 sees a link to the screen in the comments report's run dialog; with it unset, that account sees no run controls, since the dialog would have nothing in it but its close button. Read in [polis2Signup.js](../client-report/src/util/polis2Signup.js).

### Third Party API Credentials

(Requirements depend on the selected integration and launch path. Missing values do not universally disable a feature cleanly; constructors and request paths can fail. See the [service inventory](deployment-configuration.md#external-service-touchpoints).)

- **`GA_TRACKING_ID`** For using Google Analytics on client pages.
- **`GOOGLE_CREDENTIALS_BASE64`** Required if using Google Translate API. (See below).
- **`GOOGLE_CREDS_STRINGIFIED`** Alternative to **`GOOGLE_CREDENTIALS_BASE64`** (See below).
- **`AWS_REGION`** Used for some data import/export.
- **`AWS_ACCESS_KEY_ID`**, **`AWS_SECRET_ACCESS_KEY`** Useful for AWS SDK operations.
  Leave both **unset** in production to use the AWS default credential provider
  chain (the EC2 instance role). Set both to real static credentials to use them
  explicitly; temporary credentials are not supported here, as `AWS_SESSION_TOKEN`
  is not read — put those on the default chain instead. Setting either to the
  literal string `local` is rejected when the shared DynamoDB builder would otherwise use the default chain: the SDK's environment provider would send
  that placeholder to AWS, so the DynamoDB clients refuse to start and report
  `polis_err_aws_credentials_placeholder`. Its explicit local-endpoint branch bypasses that guard and supplies public emulator credentials ([builder:160](../server/src/utils/dynamoClient.ts#L160)). For local development set
  `DYNAMODB_ENDPOINT` (and `AWS_S3_ENDPOINT` for MinIO) instead. These two
  variables are shared by every AWS client in the server and delphi containers —
  DynamoDB, S3/MinIO, SES and SQS — so declare each exactly once per environment
  file. The explicit credential-pair/placeholder rules above belong to the server
  [shared DynamoDB builder](../server/src/utils/dynamoClient.ts#L52); they do not
  establish identical credential behavior for every Python or AWS client.
- **`ANTHROPIC_API_KEY`** For using Anthropic as a generative AI model.
- **`GEMINI_API_KEY`** For using Gemini as a generative AI model.
- **`OPENAI_API_KEY`** For using OpenAI as a generative AI model.

### Delphi LLM Selection

The `delphi` service has no `env_file`, so it sees only the keys its `environment` block lists ([Compose:137](../docker-compose.yml#L137)). Setting any other key in `.env` or the production env document has no effect on the job service. `delphi/tests/test_compose_math_env.py` fails if the Delphi code reads a provider or model key that Compose does not forward.

- **`LLM_PROVIDER`** Topic-naming provider: `anthropic` (Batch API) or `ollama`. Compose fallback `anthropic`.
- **`ANTHROPIC_MODEL`** Narrative-report model, and the topic-naming fallback when `ANTHROPIC_TOPIC_MODEL` is empty.
- **`ANTHROPIC_TOPIC_MODEL`** Topic-naming model. Resolution order is `ANTHROPIC_TOPIC_MODEL`, then `ANTHROPIC_MODEL`, then `claude-haiku-4-5-20251001` ([topic_naming:76](../delphi/umap_narrative/topic_naming.py#L76)). Compose fallback empty.
- **`TOPIC_BATCH_MAX_WAIT_SECONDS`** Longest wait, in seconds, for one layer's Anthropic topic-naming batch. Compose fallback `1800`.
- **`SENTENCE_TRANSFORMER_MODEL`** Local embedding model for the narrative pipeline, kept to its first 384 dimensions and normalized. Compose fallback `ibm-granite/granite-embedding-311m-multilingual-r2`. With `DELPHI_EMBED_MODEL_PATH` set (the Compose default) it must name the directory's model or be empty, else the run is refused. Without it, the default model is fetched by name once, at the revision in `delphi/embedding-model.lock.json`, and checked against that lock before every load; any other name is loaded from the model hub as given, unchecked.
- **`DELPHI_EMBED_MODEL_PATH`**, **`DELPHI_EMBED_MODEL_LOCK`** The embedding model's directory and its lock; every file is checked against the lock before the model loads, and nothing is downloaded. Compose fallbacks for the `delphi` service are the copy baked into the image, `/opt/polis/embedding/granite-embedding-311m-multilingual-r2` and `/opt/polis/embedding/granite-embedding-311m-multilingual-r2.lock.json`, the same as the Delphi shadow's. Another model needs both, with `SENTENCE_TRANSFORMER_MODEL` naming it.
- **`OLLAMA_HOST`**, **`OLLAMA_ENDPOINT`**, **`OLLAMA_MODEL`** Used only when `LLM_PROVIDER=ollama`. `OLLAMA_ENDPOINT` is the older name for `OLLAMA_HOST`. Compose fallbacks are empty.

### Comment Embeddings Table

Off by default; nothing changes until it is set, and off is today's behaviour byte for byte.

- **`DELPHI_EMBEDDINGS_TABLE`** (default off) When set to exactly `1`, the Delphi job daemon and the graph stages store and read comment embeddings as one row per comment in the `delphi_comment_embeddings` table (migration 000038) instead of the `Delphi_CommentEmbeddings` codec family, which a few thousand comments of 384 floats already overflow at the family's 64 MiB bound. It is read by the `polis-jobs` daemon ([config.rs](../queue-rs/src/jobs/config.rs)) and carried from the daemon into each Delphi child through the job frame, never through the child's environment (graph children run with a cleared environment). Because the Delphi service does not read it from its own environment, it is not listed in the `delphi` Compose `environment` block. With it on, both the graph path (`graph_embed`/`graph_cluster`) and the full pipeline store their vectors in the table.
- **`POLIS_JOBS_EMBEDDINGS_REUSE`** (default off) When set to exactly `1` on a `polis-jobs` daemon that also has `DELPHI_EMBEDDINGS_TABLE=1` and `POLIS_JOBS_INPUT_BUNDLE=1`, a full-pipeline run is handed its conversation's stored comment embeddings for the run's model (`inputs/embeddings.spool` in the attempt directory, named by the frame's `inputs.embeddings`), read on the input bundle's connection before the run starts ([reuse.rs](../queue-rs/src/jobs/reuse.rs)). The run uses a stored vector for a comment when the stored model name equals the run's exactly, that name pins the computation, and the comment's id is stored with the SHA-256 of its current text; it encodes only the other comments, in one batch, and when no comment needs encoding the embedding model is not loaded. **A name pins the computation only in the form `<repo>@<revision>:<dims>`, with the revision a full 40-hex commit id** (the shipped granite model's stored name has this form); any other name, such as `sentence-transformers/all-MiniLM-L6-v2`, is never reused: the daemon writes no file for it (reason `unpinned`) and the run refuses such a file even if offered. The daemon's whole preparation of the file (every exchange on the connection and the file's write) has one 15-second deadline; past it the run goes on without the file (reason `timeout`) and the connection's socket has been closed. Any doubt (no file, another model, an unpinned model, a file that fails its checks or exceeds the 256 MiB spool bound) means the run encodes everything, as without the switch, and never fails or retries the run on that account. What a reader of the run sees: the `embed_encode` step (in the step log and in the run's record of its steps) carries `embeddings_reused` and `embeddings_encoded`, and, when nothing was reused, `embeddings_reuse` with one word saying why (for example `empty`, `model`, `unpinned`, `file`, `timeout`); `embed_load` says `model_source` `none` when the model was not loaded. The run hands every vector it used to the table, where a comment already stored with the same text adds no row, so each comment's vector is stored once and the run's embedding set covers them all. A comment stored under a different text than this run's is refused by the table (`embedding text conflict`) and fails the run's store, as it does without the switch: comment text has no ordinary editing path, so the conflict is a provenance problem to look at, not something to hide. Rows are offered only from a closed embedding set: a row whose first writer never closed its set is never offered, and every later run encodes that comment again; a set that closed is offered even if its attempt failed afterwards. It is hard-set on in the `delphi-shadow` Compose service and off everywhere else.

### Topic Map Document

Off by default; nothing changes until it is set, and off is today's behaviour byte for byte.

- **`DELPHI_TOPIC_MAP_DOCUMENT`** (default off) When set to `1` (surrounding white space is ignored; any other value is off) on a Delphi job daemon whose results go to Postgres (`DELPHI_RESULT_BACKEND=postgres`), each full pipeline run ends by storing its topic map in its own result batch, beside the families it is drawn from, as the family `Delphi_TopicMapDocument` (migration 000049 must be applied first, or the run fails when the daemon stores the family). The daemon passes its environment to the run, which reads the setting in [topic_map.py](../delphi/polismath/delphi_storage/topic_map.py) and calls the image's `polis-topic-map store`. A map is the `polis-topic-map/1` document, its gzip and its SHA-256; a run with nothing to draw, or whose document would be a row over 1 MiB, stores one `no_map` row with the reason; beside either, an `execution` row holds the run's own record of its steps (its comment selection and counts, each step's seconds, the parameters of UMAP, the clustering, the keywords and the topic naming), which the document's provenance repeats. If the generator fails (it is missing, does not run, times out, refuses the run's families or writes something else), the run does not fail: its other results publish as they would without the setting, an error is logged, and the family holds one `no_map` row with reason `generator_failed` and a `failure` naming which of those it was (never the generator's message). The document holds no per-comment text. Who wrote each topic name (a model, or a fallback after a missing or empty response) is recorded by the naming itself in the execution row, never read from the name: a name recorded as the model's is kept as the model wrote it (the stored-name rule `polis-topic-map.names/3`; the provenance counts them as `written_by_model`), and nothing checks it to be free of a comment's words; of every other name only generic ones (`Topic <n>`) and the keyword fallback's keywords are kept, never the example comment the fallback appends, and the rest are shown as `Topic <n>`. Nothing calls a model. In Compose it is passed to the `delphi-shadow` daemon only (`${DELPHI_TOPIC_MAP_DOCUMENT:-0}`); a run of any other backend stores nothing and logs that it did not. `DELPHI_TOPIC_MAP_BIN` names another generator binary (tests only). For runs stored before the setting, `polis-topic-map from-run --env ENV --job ID --out DIR`, run where the daemon's queue settings are, writes the same family file and the document to a directory and never writes to the database (a run stored before the step has no execution record, and its document says so).

  **Rollback floor: once a run has stored a map, no release older than the one that added this setting can run or read that run's conversation in that publication scope.** An older Delphi image refuses every later run whose previous results hold the family (`unsupported base family`), and an older Rust API refuses that run's typed run record (the family is not one it knows). Turning the setting off afterwards does not remove stored maps (stored results are immutable) and does not restore compatibility. Before setting it, make the release that added it the oldest release either the Delphi service or the API will be rolled back to.

### Delphi Shadow Job Graphs

`DELPHI_SHADOW_GRAPH_CONVERSATIONS` is a comma- or whitespace-separated list
of conversation codes. It is empty by default: no graph admission, graph
polling, additional roster query, or graph log is made. Only list conversations
whose comments are already public: the current graph copies comment text into
immutable snapshots, and has no retention delete path. The featured set is
independent and unchanged.

`DELPHI_SHADOW_GRAPH_ENV` defaults to `shadow-graph-1` and must be a distinct
`shadow-` namespace from `DELPHI_SHADOW_ENV`. Enabling the list requires the
separately installed admission-function extension and a daemon claiming the
four graph stages in that namespace. Without those prerequisites, keep the
list empty. This code does not change the served result namespace.

Graph runs have four job ids: embedding, UMAP with EVoC, TF-IDF keywords, and
keyword topic labels. The last step writes model `none` and no narrative.
Admission refuses more than 2,000 comments or a specification over 1 MiB.
The existing shadow pacing, daily run and storage budgets apply. The scheduler
waits for every node and confirmed process exits, publishes with a generation
check, and logs each job id, run id, stage, elapsed execution seconds and bytes.
Finished results are retained when a later node fails. A deadline or dead node
cancels unfinished nodes through the queue's fenced management operation.

### Delphi Shadow Comment Rules

Every Delphi shadow full-pipeline run embeds every comment of its
conversation, and lays out (UMAP), clusters (EVoC) and names the comments of
one rule. Every conversation the shadow runs is run under
`participant_visible/1`. Two lists of conversation codes add runs under the
other rules; they replace nothing. Both are read as `DELPHI_SHADOW_BENCHMARK`
is: commas or white space, a repeat kept at its first place, an entry that is
not 1 to 64 letters and digits refused at startup by its position. Both are
empty by default, and then every run is as it was.

| Rule | Lays out | Run for |
|---|---|---|
| `participant_visible/1` | what participants are shown (the server's participant comment list) | every conversation the shadow runs |
| `all_comments/1` | every comment: unmoderated, moderated in and moderated out | the conversations `DELPHI_SHADOW_ALL_COMMENTS` lists, as well |
| `all_but_moderated_out/1` | every comment but the moderated-out ones, whatever strict moderation says | the conversations `DELPHI_SHADOW_ALL_BUT_MODERATED_OUT` lists, as well |

A conversation on both lists runs under all three rules. Each (conversation,
rule) is its own job:
- its own admission key and run record, which names the rule
  (`config_effective.selection`, with the digest and count of what it lays
  out);
- its own publication scope (`delphi`, `delphi:all_comments`,
  `delphi:all_but_moderated_out`), so no rule's results replace another's;
- its own decision whether anything changed, read from its newest run in the
  database.

A run under a list's rule is made when what that rule keeps has changed since
its newest run, within the same rerun interval. A moderation that does not
change what a rule keeps runs nothing under it. A selection that changed and
changed back runs again, because the run it would return to has been
superseded. Two codes of one conversation in one list are one run.

A list adds runs, not candidates: a listed conversation is run only when the
benchmark, featured or current set picks it, within the same comment cap,
pacing, time and storage limits, after the sets' own runs. Taking a code off a
list stops new runs under that rule and deletes nothing. Every run under a
list's rule checks, in the same database snapshot as its census, that a code
of that list still names the conversation; when none does, nothing is queued
and the codes are read again. The job-graph path is separate and follows none
of these rules. No reader serves these runs.

### Delphi Shadow Named Runs

A named run gives the topics of a finished keyword run names written by a
model: Claude Sonnet through Amazon Bedrock, naming prompt version 1, fixed in
code (`bedrock.claude-sonnet-5-5.p1.default`). It is off by default. With the
list empty nothing is read for it, no line is written about it, and every run
is as it was.

| Setting | Default | Meaning |
|---|---|---|
| `DELPHI_SHADOW_NAMED` | empty: nothing is named | Conversation codes, read as `DELPHI_SHADOW_BENCHMARK` is. Each must also be on `DELPHI_SHADOW_BENCHMARK`, or the scheduler refuses to start, naming the entry's position, never the code. |
| `DELPHI_NAMING_DAILY_MAX_USD` | empty or 0: no named run is admitted | The most the named runs of one UTC day may cost, in US dollars, 0 to 50. Read by the scheduler only when the list is set. |
| `DELPHI_NAMING_RUN_MAX_USD` | empty: 0.50 | The most one attempt of a named run may cost, in US dollars, 0 to 2; three times it must be no more than the daily limit, or the scheduler refuses to start. The naming program in the executor refuses a run whose worst case is over it; the scheduler counts each named run at it. Read by the scheduler only when the list is set. Give both services the same value. |
| `DELPHI_NAMING_BEDROCK_INPUT_USD_PER_MTOK` | empty: no price, no request | The naming model's Amazon Bedrock price for input, in US dollars per million tokens, above 0 and at most 100. Read by the naming program in the executor (`delphi-shadow`) only. |
| `DELPHI_NAMING_BEDROCK_OUTPUT_USD_PER_MTOK` | empty: no price, no request | The same for output tokens. |
| `DELPHI_NAMING_BEDROCK_PRICE_SOURCE` | empty: no price, no request | Where and when the two figures were read (free text, at most 500 characters), recorded with each named run. |

There is no default price. If any of the three price settings is empty, the
naming program refuses before reading a credential or sending anything (its
outcome is `no_price`, naming the first setting that is missing), and the run
keeps its keyword names. Bedrock is called in the executor's `AWS_REGION`,
which Compose already gives it (`us-east-1` unless the environment document
sets another).

For each listed conversation, in list order, after the benchmark, featured
and current sets' runs and the comment rules' runs, the scheduler reads the
database and:
- takes up a named run of its env that has not ended, and watches it, so at
  most one named run is in flight, whatever the scheduler's own state file
  holds;
- skips the newest finished keyword run under `participant_visible/1` if the
  same namer already named those comments (matching selection and comment-set
  digests), or an earlier ask still holds that source or those comments;
- admits a named run only when today's spend plus this run's bound, once for
  each of the queue's three attempts, is at most the daily limit.

The scheduler checks the finalized output manifest to see which names were
stored. Model names are kept. If the manifest is missing, the scheduler
counts the run as named and does not ask again. For a manifest that records
`models.topic` as `keywords`, the scheduler reads the same attempt's structured
`delphi_step/1` record for `topic_names_call`.

- A completed call with outcome `too_large` holds the same comments for the
  same namer across UTC days. The hierarchy or prompt exceeds the namer's
  fixed size limit. Adding a comment that changes the source digests, or
  changing the namer word (for example, its prompt version), allows a first
  ask for the new combination. For the same comments, raising `MAX_TOPICS`
  or `MAX_COUNTED_INPUT`, or changing the pipeline to produce a smaller
  hierarchy, leaves the hold in place unless the namer word changes.
- Every other keyword fallback becomes eligible on the next UTC day, with a
  new request key and the usual daily budget check. This includes a namer
  timeout (`namer_failed`), a provider quota error (`http_400`), a rejected
  reply, a price or per-run cap that can change, and a missing or unreadable
  call outcome. A newer keyword run with the same digests also waits until
  the next UTC day. If the fallback persists, the scheduler can ask once per
  UTC day, and each ask stores a whole result set.

A named run that failed or was cancelled is not asked again for the same
keyword run.

Today's spend is read from the run records at every decision, never from
the box: every attempt of a named run of the env started since the start of
the UTC day (by the database's clock), counted at the run cap frozen into
that run's configuration, plus one cap for each named run not yet ended that
has no attempt yet. An attempt sends at most one request, so this can count
more than was spent and never less. The queue gives a run up to three
attempts, and each attempt that reaches the naming step may send its one
request, so a run repeated after a failure past the send (a box lost while
its request was out, or a later step of the run failing) counts at its cap
once per attempt: one named run can send up to three requests. The limit
is checked when a run is admitted, with room for all three attempts, and no
other named run is admitted until it has ended, so with one scheduler the
day's count never passes the limit. An attempt is counted on the UTC day it
started, not the day its request left: an attempt started just before
midnight UTC whose request leaves after it is counted on the earlier day, so
by when the money left one UTC day can carry one run cap more than its
limit. A run already admitted keeps its remaining attempts when the limit is
lowered; the lower limit only stops further admissions. The named run is its own job in its
own publication scope (`delphi:names:<namer>`), so it never replaces the
keyword run it names. The two reads run on the scheduler's own read login,
which needs to read `delphi_jobs`, `polis_queue_attempts` and
`polis_queue_logs`.

Known limits:
- The spend read scans every run record of the shadow's env at each
  decision while the list is set, so its cost grows with the shadow's
  history; a read that times out admits nothing.
- Two schedulers running at once with different lists (an overlapping
  deploy) can each admit a named run, so the day can pass its limit by up to
  one more run's three attempts.

### Delphi Shadow Resources

Read only where the Delphi shadow runs (its services start on the exact line `DELPHI_SHADOW_ENABLED=1`). Compose alone reads this key, for the `delphi-shadow` container's limit; no service sees it.

- **`DELPHI_SHADOW_CONTAINER_CPUS`** (`delphi-shadow`, default `2`) the shadow daemon's CPU limit ([Compose:541](../docker-compose.yml#L541)), behind the lowest CPU weight of any service. The daemon runs one library thread (torch, Numba, OpenMP, OpenBLAS) per CPU of the limit; a positive number sets that many CPUs. `0` removes the limit: the shadow then takes the CPU nothing else is using and its libraries count the box's CPUs. Measured with `make check-delphi-shadow-cpu-priority` ([local checks](local-checks.md)), the math engine's recompute ran, while the shadow embedded, about 5-7 % slower with the 2-CPU limit and 9-13 % with none on a 12-vCPU arm64 host, and 16-17 % and 41-43 % on a 6-core, 12-thread x86 desktop with hyperthreading. Keep a limit on a burstable instance, where an unlimited shadow would spend the CPU credits the whole box runs on.

### Derived Topic Maps

A derived job makes something new from a Delphi run that is already stored, and nothing else: it reads that run's stored results and stores its own output in a result batch of its own, without running any pipeline step or model again. One kind is the topic map: for a stored run that has no topic map, a derived job draws one from the run's stored layout, clusters and topic names. The run's own results are never changed. A derived job is recorded once per run (migration 000050), so asking again finds the same job.

Everything here is off by default. **The first deployment of a release carrying the derived worker must have all four switches off. Let that deployment succeed before enabling any of them**, so the previous successful revision also knows this service. Existing services keep their configuration; validation additionally checks that the switched-off worker has no container.

**Before deploying any release from before this feature**, turn admission and backfill off, turn the worker off, and deploy a release that knows `delphi-derived-worker`. Verify that its container is absent, including stopped containers, before deploying the older release. Clear the derived settings before that downgrade. A direct downgrade with the container present fails: the older hook lists it, but its `rm -s -f delphi-derived-worker` exits 1 because the old Compose file does not know the service, leaving the container running. This occurs with Compose v2.40.0 and v5.6.0. Changing the settings alone does not remove the container; they are not rolled back with the application revision.

The carrying release already removes switched-off worker containers during AfterInstall. ValidateService silently confirms absence using `ps -a -q delphi-derived-worker`; a leftover container or an inventory error fails validation with a downgrade warning. The selected worker remains optional: failure to run it is reported without failing deployment. These checks cannot change an older release's hook or make a direct downgrade safe while the worker exists. ApplicationStop continues to defer shutdown until migrations succeed.

Four switches, each `1` for on and anything else off, in the order one would turn them on:

1. **`POLIS_JOBS_DERIVED_WORKER`** (`delphi-derived-worker`, default `0`) the worker, on the Delphi box. The deploy hook starts its service only on the exact line `POLIS_JOBS_DERIVED_WORKER=1`, after reading its composed settings back (it is not started, and the deploy goes on, when it has no job queue login `QUEUE_DATABASE_URL`, TLS without `POLIS_JOBS_CA_FILE` or a nonempty `POLIS_JOBS_HOST_ALLOWLIST`, an env other than the shadow's `DELPHI_SHADOW_ENV`, the web login as `DATABASE_URL`, or a volume). Alone it runs only derived jobs already asked for; with none, it waits. It claims only jobs of worker class `derived`, which no other daemon claims. It uses the job queue's own login and at most three connections (never the web services' pools), one CPU, a 1 GiB memory ceiling, the lowest CPU weight and the highest OOM score, and keeps nothing on the box (no volume, a read-only root). With its switch on, the deploy check prints one line saying whether it runs; running is optional. With the switch off, a remaining container fails validation as described above.
2. **`POLIS_API_DELPHI_TOPIC_MAP_DERIVED_READS`** (`polis-api`, through its env file like every route switch; read only when `POLIS_API_DELPHI_TOPIC_MAP_READS=1`) the report topic map route also looks for a derived map: a run without its own map is served the map its derived job made, and the reply names both the run and the job that made the map. Alone, with no derived job, every reply is unchanged. Its login needs `SELECT` on `delphi_job_aliases`; without it no derived map is found (one log line says so) and replies stay unchanged.
3. **`DELPHI_SHADOW_DERIVED_BACKFILL`** (`delphi-shadow-scheduler`, default `0`; needs `DELPHI_SHADOW_ENABLED=1`) the Delphi shadow's scheduler finds every stored run of the shadow's env without a map and asks for its map job, a few at a time. Its settings are in `docker-compose.derived.yml`, which the deploy hook adds only on the exact line `DELPHI_SHADOW_DERIVED_BACKFILL=1`; the scheduler then runs as `polis-topic-map shadow-scheduler` (same image, same limits). `DELPHI_SHADOW_DERIVED_PER_CYCLE` (default `2`, 1-20) is the most admission calls it makes in one cycle, whatever each answers (a job queued, one already there, a refusal), and the most queued or running before it asks again; `DELPHI_SHADOW_DERIVED_DAILY` (default `100`, 1-2000) the most derived jobs of the shadow's env made per UTC day, by any asker and for any conversation; `DELPHI_SHADOW_DERIVED_EVERY_SECONDS` (default `3600`, 60-86400) its rest after a pass that found nothing owed. It keeps the shadow's own pauses (math engine lag, database latency, disk, storage).
4. **`POLIS_JOBS_DERIVED_ADMISSION`** (`delphi-shadow-scheduler`, default `0`) lets the backfill's requests be recorded as jobs. Without it the backfill logs `derived_held` `admission_off` and makes no derived storage reading, inventory or admission call. The deploy hook composes it `0` whenever no worker was started on the same deploy, so nothing is asked that nothing would run.


Derived maps have a separate budget, **`DELPHI_SHADOW_DERIVED_STORAGE_BYTES`** (default `1073741824`, 1 GiB; integer range 1048576-1099511627776, checked at scheduler startup). The scheduler stops derived requests when its latest stored-byte estimate is at or above this budget, or no usable reading exists. It reads only with backfill and admission both on and after the full-run cycle allows derived work. A successful reading is refreshed when at least five minutes old; a failed reading leaves the total unknown and retries on the next eligible cycle. The reading precedes the backfill's inventory-rest, queue-depth and daily-cap checks, so those holds do not suppress it.

This is a per-environment growth threshold, not a reservation or a hard database-size ceiling. The reading includes terminal derived jobs in this scheduler's environment, including retained output from their earlier attempts; queued or running jobs are not yet included. Jobs can finish between readings, and requests reserve no bytes for their eventual output. The per-cycle and daily limits constrain this scheduler, not independent askers. Other environments need their own budgets, and retained maps from an environment with no scheduler remain outside the active schedulers' derived totals. Keep aggregate database headroom for all environments and work still in progress.

The total comes from one read-only statement. It counts 16 KiB of queue rows per terminal job, result-family records and log lines, and estimates result-row bytes from family row counts, wire lengths and environment length. It excludes embeddings and graph records, which derived maps do not store. The checked-in small, large and no-map examples estimated above the existing measurement model; the large example was about 3.2 times its result rows and 2 times its whole job. This is a calibration, not a proven upper or lower bound on storage files, indexes, WAL or bloat.

Full runs keep their original ledger and budget. A fresh listing excludes derived jobs of every environment. A ledger already saved by an older release can contain derived bytes: those bytes remain as a conservative overcount after upgrade, without being added again from the separate reading. Its total does not clear at midnight or on ordinary restart; only the daily counter rolls over. Do not delete the scheduler's state file to correct it, since that file also holds run and graph progress. The separate derived reading changes no full-run budget decision, but it runs synchronously and delays the next cycle. Its statement timeout (30 seconds by default) bounds server execution, not a silent network connection or the whole cycle.

What one sees, with all four on: the scheduler's log lines `derived_*` (counts and closed words), and the admission's own line for each job it records (the source and derived job ids, the env and the derived key's SHA-256; never a conversation code or id); jobs of kind `derived` in the job tables, a few at a time; then, on the report's topic map page, maps for stored runs that had none, each saying which run it came from and which job made it.

The way back: turn the switches off in the reverse order (admission, then the backfill, then the worker; the reader last or not at all) and deploy. Nothing is deleted: the derived jobs and their maps stay stored. With the reader switch on they are still served; with it off the route answers exactly as it did before derived maps. A job running when the worker is removed is retried by a worker after its lease, or waits queued while no worker runs. After the container-removal sequence above, an older release has no derived worker, scheduler or reader and ignores these rows: its daemons claim only their own classes. The migration's down file refuses once any derived job exists, and the way back never needs it.

### Topic reports

The report-only name of `POLIS_JOBS_DERIVED_REPORT_ONLY=1` understates its scope. A worker with this setting claims and recovers topic report numbers, topic report text and blocs preview numbers jobs in its queue environment and never claims or recovers topic map jobs. Unset or `0` keeps the full derived class. Other values stop startup. A confined worker requires both operation-filtered queue functions from migration 000059. This setting does not admit jobs or enable text. For a managed deployment, set it in the fetched settings document. The hook applies it only to the derived worker and checks the running worker against the requested scope.

Report jobs use the existing `delphi-derived-worker`. Enable `POLIS_JOBS_DERIVED_WORKER=1` on one Delphi worker for the chosen `DELPHI_SHADOW_ENV`. Stop older map-only consumers of that derived queue before admitting a report. The worker processes one job at a time. The two admission switches start off and work requires an explicit command.

| Project setting | Effect |
| --- | --- |
| `POLIS_JOBS_TOPIC_REPORT_NUMBERS` | `1` permits `polis-topic-map report-numbers-admit` to capture inputs and request a numbers job. |
| `POLIS_JOBS_TOPIC_REPORT_TEXT` | `1` permits `report-text-admit` and enables paid text processing on the same worker. |
| `POLIS_TOPIC_REPORT_TEXT_CAP_MICRO_USD` | Lifetime reservation ceiling in millionths of a US dollar. Paid text requires an integer from 1 through 50000000. The default is zero. Set a matching hard limit on the dedicated provider workspace. |
| `POLIS_TOPIC_REPORT_READ_DATABASE_URL` | Dedicated capture and visibility reader for the derived worker. Grant its login the `polis_topic_report_reader` role. |
| `POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY` | Provider key for paid text processing on the derived worker. |
| `POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL` | Dedicated read-only login for published results and report identity reads on the main API. Create this login as a member of `polis_topic_report_page_reader`. |
| `POLIS_API_DELPHI_BLOCS_DATABASE_URL` | Dedicated read-only login for stored blocs previews on the main API. Create this login as a member of `polis_blocs_page_reader`. |

Put these four credentials in the fetched deployment settings as unquoted, single-line `NAME=value` entries.

Before writing settings, the hook requires each input (the fetched document or a separate web environment file) to be plain if it mentions a credential name above, the worker scope name or a file selector name as a whole word, even in a comment or value. A plain document contains no carriage returns, and each LF-delimited line is empty, starts with `#`, or starts with an assignment matching `[A-Za-z_][A-Za-z0-9_]*=`. If the first nonblank character of the value is a single or double quote, that quote must immediately follow `=`, its match must end the line, and the text between them must contain neither that quote nor a backslash.

On each deploy the hook rebuilds private files under `/opt/polis/service-settings` with directory mode `0700` and file mode `0600`. It also writes the shared `.env` with mode `0600`, removing the credentials and worker scope before running Compose or migrations. A replacement host uses the same settings document. If a separate `SERVER_ENV_FILE` exists, web services use a copy with the scoped settings removed. If it is missing, they use the sanitized deployment document.

Remove `POLIS_TOPIC_REPORT_API_ENV_FILE` and `POLIS_TOPIC_REPORT_WORKER_ENV_FILE` from managed deployment settings. A nonempty legacy selector disables report credentials for its service because a replacement host cannot recover an operator-installed file.

Use different PostgreSQL logins for all three readers, each separate from the queue, web and participation logins. Put the explicit login in the URL authority, percent-encode reserved characters in the password and omit the `user` and `options` query parameters. The worker uses the queue’s TLS CA and host allowlist for both endpoints. Both API readers use the API’s TLS CA and host allowlist and the password from their own URL. Before web replacement the hook constructs each selected reader’s connector. For topic reports, if the selector and read switch disagree, the reader is unavailable, or its connector check fails, the hook switches off the report read and removes only `delphiTopicReport` from the effective route list. The report endpoint then follows the normal Node 404 path. Correct the source settings and redeploy to retry. Invalid report worker settings skip the optional worker.

From the deployed project directory, with root access to the generated environment files, run admissions with `docker compose -f docker-compose.yml -f docker-compose.images.yml --profile delphi-derived-worker exec -T delphi-derived-worker polis-topic-map` followed by the admission subcommand and its arguments. This uses the running service’s credentials and settings. Postgres holds the captured inputs, reservations and published results. A report read never admits another job. To withdraw, remove the report route and its paired read switch, turn off text and numbers admission and redeploy. Keep the derived worker enabled if other derived jobs still need it.

### Math Worker

The math worker (`math-worker`, the job daemon `polis-jobs` as worker class `math_compute`) runs PCA, k-means and representativeness as jobs on the Postgres job queue, each its own job in the graph. For each listed conversation, every update `math-python` writes is followed by a PCA job, then a k-means job, then a representativeness job; when updates come faster than the jobs, the updates in between are skipped. Each job reads the votes up to that update and stores its result in the job tables (migration 000051). Nothing serves those results. `math-python` stays the math engine and the one writer of `math_main`; the worker takes no lock of its and changes none of its settings.

It is off by default. The settings; only `math-worker` reads the ones named for it, except on the queue worker boxes, whose daemon refuses two of them (see "Not together with the queue worker boxes" below):

- **`POLIS_JOBS_MATH_WORKER`** (default `0`) `1` is on, anything else off. The deploy hook starts the service on the Delphi box only, on the exact line `POLIS_JOBS_MATH_WORKER=1`. With `make`, the same value in the env file starts the service with the others.
- **`POLIS_JOBS_MATH_CONVERSATIONS`** (default empty) the conversations, as numeric conversation ids (`zid`), comma-separated, at most 1000, none twice. Not conversation codes. Empty is none, never all. This list also limits computation of previously queued math jobs. An unlisted job is parked before its inputs are read, without consuming its attempt budget or ending its chain. It becomes eligible again after 15 minutes; if listed then, the original job runs even when Python has written no newer update. Parking still adds an attempt-history row each cycle. Each continuously unlisted job can add up to four attempt-history rows per hour, so 46 such jobs can add up to 184 per hour (4,416 per day). Unfinished jobs retain that history. After parking a job, the worker claims again at the same priority. It yields after 64 parks or when it reaches the pass time limit after a park. At either bound it observes the normal database pace and skips the idle poll. In one priority lane it can therefore park 46 older jobs and reach a listed job in the same pass if time permits.
- **`POLIS_MATH_QUEUE_DATABASE_URL`** (no default; a secret) the worker's own database login. See "Its login" below.
- **`POLIS_MATH_QUEUE_ENV`** (default `math-1`) the queue env its jobs and results are kept under, 1-64 characters of `[a-z0-9_-]`. Give it a name no other service uses, and never one that begins with `shadow-`: the Delphi shadow's storage budget counts the jobs of every `shadow-` env. Every other read of the job tables by the other daemons and by the report routes (claims, lease sweeps, depth, the job lists) names its own env, so under a name of its own none of them sees these rows. Changing it starts every conversation's jobs again from `math-python`'s stored update.
- **`POLIS_JOBS_MATH_STEP_MAX_SECONDS`** (default empty) the longest a step may run, `kind=seconds` pairs of `math_pca`, `math_kmeans`, `math_repness`; a kind not named, or an empty setting, is 900 seconds. A step that runs past it ends its attempt and the process exits 4 and is restarted.
- **`POLIS_JOBS_DATABASE_PACE`** (default empty, which is `3`) how light the worker is on the database: after each piece of its work there (the query for what is due, one admission, one job's reads and writes) it waits this many times as long as that took, at most an hour, whether the work succeeded or not. With 3 it is on the database at most a quarter of the time, so it takes at most a quarter of one CPU on average, its first pass over the whole list included. A whole number, 1 to 1000; a larger one is slower and lighter. The comment scores worker reads the same setting.
- **`POLIS_JOBS_MATH_KEEP_RESULTS`** (default empty, which is `all` — removal off) how many stored math results to retain per listed conversation for each of PCA, k-means, and representativeness. Unset, empty (`""`), and explicit `all` all keep every stored result and run zero cleanup SQL, so deploying a capable release does not delete history until an operator deliberately enables removal. A canonical integer `1`..`100` opts in to bounded removal keeping the newest `N` results per kind (and always retaining the last successful result of each kind through a failed or pending replacement). Any other value (including `0`, negative numbers, values above `100`, leading zeros, or whitespace) fails closed at startup with exit code `2`. Returning the setting to `all` (or empty) and restarting the worker stops future deletion (already-removed rows are not restored).
- **`POLIS_JOBS_TRANSPORT`**, **`POLIS_JOBS_CA_FILE`**, **`POLIS_JOBS_HOST_ALLOWLIST`** are shared with the other job daemons: verified TLS (`tls`, the default) against the CA file, and the exact host names the URL may name. The Delphi image holds the RDS CA bundle at `/etc/polis/rds-ca.pem`.

The label it follows is the one `math-python` writes (`MATH_PYTHON_ENV`, default `python`); it has no setting of its own. The largest capture it accepts (`POLIS_JOBS_MATH_MAX_CAPTURE_BYTES`) keeps the worker's own default, 4 MiB: Compose does not pass it, because the worker refuses an empty value.

**Its login.** One login that is a member of `polis_queue_executor` and `polis_math_worker` and of nothing else that reads or writes the job tables: not `polis_queue_owner`, not a superuser, no grant of its own on a `polis_queue_*` table. The worker checks this when it starts and exits 2 on a login that holds more, so neither `DATABASE_URL` nor the other daemons' `QUEUE_DATABASE_URL` can be used. An administrator creates it once:

```sql
CREATE ROLE polis_math_jobs LOGIN CONNECTION LIMIT 20 PASSWORD '...';
GRANT polis_queue_executor, polis_math_worker TO polis_math_jobs;
```

The limit has room for the comment scores worker, which uses the same login (see its own "Its login" below).

Use only letters and digits in its password. Compose reads the env document on every box: it drops a `$` and the letters and digits after it from a value, and a value that opens with a quote and does not close it makes every Compose command fail, for every service, with the value printed in the deploy log.

**Not together with the queue worker boxes.** The boxes of the worker classes (the CDK's `-c enableLargeClass=true`, off by default; see Large Memory Class) start `polis-jobs` with the whole env document, and that daemon refuses `POLIS_JOBS_MATH_WORKER=1` and a `POLIS_JOBS_MATH_STEP_MAX_SECONDS` that is not empty: it exits 2, and the deployment to those boxes fails. So do not have the math worker and those boxes on at the same time until the command that starts their daemon (`cdk/launchTemplates.ts`) overrides both, with `POLIS_JOBS_MATH_WORKER=0` and an empty `POLIS_JOBS_MATH_STEP_MAX_SECONDS`.

**The deploy.** The hook reads the composed settings back before it starts the worker. It does not start it, names the settings that are wrong (never a value) and goes on with the deploy when the command, switch, class or kinds are not the math worker's; the conversation list is empty or is not numeric ids; the label is not both the one `math-python` writes and the one the readers serve (`MATH_ENV`); the queue env is another service's or begins with `shadow-`; the database URL is missing or its login is another service's (the comment scores worker's is the same one, and may be); the transport is not `tls` with a CA file and a host list; or the service has `DATABASE_URL` or a volume. The names are the container's: `math-worker.QUEUE_DATABASE_URL` is `POLIS_MATH_QUEUE_DATABASE_URL` in the env document, `math-worker.QUEUE_ENV` is `POLIS_MATH_QUEUE_ENV`, and `math-worker.POLIS_JOBS_MATH_ENV` is `MATH_PYTHON_ENV`. Ten seconds after the start the deploy log says whether the worker is up and logged in to its database; if it is not up, its last exit code (2, a setting or the login is refused; 3, the database lacks migration 000051); and if it is running but not logged in (a wrong password or host, which it keeps retrying), that. The worker's own log line has the reason. The worker never fails a deploy.

**Resources.** One CPU, a 2 GiB memory ceiling, the lowest CPU weight and the highest OOM score. Measured on a conversation of 1.03 million votes, the largest step (PCA) peaked at about 0.95 GiB, and one update's three steps took about 8 seconds. Its database work is the part that matters to the votes, and it waits between its pieces (`POLIS_JOBS_DATABASE_PACE`). Measured with the database in a container of two CPUs, the document column `json` and 51 conversations listed, the largest of 1.03 million votes with a document of 7.3 MB: the first pass over all of them took 2 minutes, and the worker took 0.04 of one CPU of the database on average and 0.14 in its busiest 10 seconds. With nothing due it asks every 30 seconds. A document the database cannot read in 2 seconds is deferred (`deferred math_pca for conversation ...: capture_retry: SQLSTATE 57014; attempt:N`). Its retry count and timestamp are stored in Postgres on the chain: the retry eligibility delay is 60, 120, 240, 480, then capped at 900 seconds. Normal polling, pacing and other queued work can delay the actual try further. Restarting or changing the list preserves that wait; a healthy database can produce the result at the same source update. Older `capture_unreadable: SQLSTATE 57014` refusals recover through this path too. A pass ends at the first statement that runs out of its time, and when the database itself fails (a lost connection, a shutdown, too many connections): the worker says so once and waits longer each time, up to 5 minutes. When the query for what is due fails for one unreadable row, the conversations are read one at a time with the wait after each. One pass begins nothing more after 30 seconds of database time, however long the list. A conversation that fails is set aside, for one minute and then longer each time up to 15, and the others go on. It holds one connection for its queue calls, one for its reads and results, and one for the lease of a running job, never from a web service's pool, and keeps nothing on the box: no volume, a read-only root. Its log lines (`polis_jobs math ...`) go where every container's on that host go; on the deployed boxes that is the Delphi role's log stream, beside `math-python`'s. It comes back after a restart of the box or of Docker (`restart: unless-stopped`). A refused setting or login, or a missing table, is tried again about once a minute, and the worker says so in its log each time.

**A refused or deferred update.** A capture that is too large or malformed remains refused until Python writes a new update. A math capture timeout (including the admission's row-order read) is retried after the durable delay above, with no operator reset or new vote required. The existing `refused_*` columns hold this temporary marker as `capture_retry`, and the due rule treats it as pending work, not a permanent rejection. A marker before the first successful capture uses a stopped placeholder chain whose job never computes; a successful retry starts the real chain. A real admission at or beyond the deferred update consumes the marker logically, even if that job later fails permanently. Such a failed chain cannot restart at the same update. Historical marker fields remain available for inspection. No schema change is required. The comment scores worker's refusal behavior is unchanged. This query finds both permanent refusals and pending retries; distinguish them by `refused_reason`:

```sql
-- updates refused, with no newer one since; 'python' is the label the workers follow (MATH_PYTHON_ENV)
SELECT c.env, c.kind, c.zid, c.refused_order_key, c.refused_reason, c.updated_at
FROM math_job_chains c
JOIN math_main m ON m.zid = c.zid AND m.math_env = 'python' AND m.math_tick = c.refused_order_key
WHERE c.refused_reason IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM math_job_results r
    WHERE r.env=c.env AND r.chain_key=c.chain_key AND r.order_key=c.refused_order_key)
ORDER BY c.zid, c.kind;
```

**On one machine.** Create the login, set `POLIS_JOBS_MATH_WORKER=1`, the conversation list and `POLIS_MATH_QUEUE_DATABASE_URL` in `.env`, and run `make start`. With the development overlay, which `make start` uses, the worker shares the Postgres container's network, so the URL is `postgresql://polis_math_jobs:<password>@127.0.0.1:5432/<database>` whatever `POSTGRES_PORT` is, and `POSTGRES_DOCKER` must be true. Without the overlay (`make PROD start`) it needs a Postgres that offers TLS. To turn it off, run `make stop` first, then remove the line, so the running container is stopped too.

**The first deployment of a release that carries this service must have it off; let that deployment succeed before turning it on.** A release from before it cannot remove its container: the older hook lists it, `rm -s -f math-worker` exits 1 because the older Compose file does not know the service, and that deploy fails. So before deploying such a release, turn the worker off and deploy a release that knows it. From this release on the hook removes such a container by its labels instead, so going back to this release from a later one does not fail on a service the later one added. With the line off, every Delphi deploy removes a container an earlier one started. Turning it on or off takes a deploy: the hook is what writes `.env` from the env document, and a restart of the box does not run it. Turning it off deletes nothing: the stored results stay, and a job that was running is taken up by the next worker after its lease.

### Comment Scores Worker

The comment scores worker (`scores-worker`, the program `polis-routing-jobs`) keeps the scores that decide which comment a participant is likely to see next, as a job on the Postgres job queue. For each listed conversation, an update `math-python` writes is followed by one job per listed rule, which reads the stored math of that update and stores every comment's score in the job tables (migration 000051); when updates come faster than the jobs, the updates in between are skipped. After each stored result it sends one `NOTIFY` on the channel `polis_routing_weights_v1`, so that a program holding that conversation's scores can read the new ones. By default neither live reply uses these scores. The program is described in [polis-math-routing/README.md](../queue-rs/polis-math-routing/README.md).

It is the math worker's loop with one job of its own, in a process of its own, so that a score never waits behind a PCA job. It needs neither the math worker nor its results: either runs without the other.

It is off by default. The settings; only `scores-worker` reads the ones named for it:

- **`POLIS_JOBS_ROUTING_WORKER`** (default `0`) `1` is on, anything else off. The deploy hook starts the service on the Delphi box only, on the exact line `POLIS_JOBS_ROUTING_WORKER=1`. With `make`, the same value in the env file starts the service with the others.
- **`POLIS_JOBS_ROUTING_CONVERSATIONS`** (default empty; required) the conversations, as numeric conversation ids (`zid`), comma-separated, at most 1000, none twice, no empty entry. Not conversation codes. It is a list of its own, not the math worker's.
- **`POLIS_JOBS_ROUTING_RULES`** (default empty; required) the rule the scores are made by, in its exact text. `{"rule":"stored-weights/1","params":{},"terms":[]}` is the one whose scores are those `math-python` writes. Write it as it is, without quotes around it. A value in double quotes whose inner quotes are not written `\"`, or whose last quote is missing, makes every Compose command fail, for every service and on every box, web boxes included, and so fails their deploy. The paired rule uses its fixed count policy. Other rules that read base counts still require an explicit policy. More than one rule is one per line; in an env document, which has one line per setting, that is a double-quoted value with `\n` between the rules and `\"` for each quote in them.
- **`POLIS_JOBS_ROUTING_EVERY_UPDATES`** (default `1`) how many of `math-python`'s updates must pass before a conversation's next job: a whole number, at least 1. Each job keeps what it read and what it made, about 2 MB for a conversation of 10,000 comments, and nothing deletes them yet, so a busy conversation wants a larger number.
- **`POLIS_MATH_QUEUE_DATABASE_URL`** (a secret) is shared with the math worker; **`POLIS_ROUTING_QUEUE_ENV`** (default empty; required) is the scores worker's own explicit queue env, distinct from `POLIS_MATH_QUEUE_ENV` (for example `routing-1`). Both `scores-worker` and `polis-api-shadow` read it through Compose. With the math worker off, this worker still needs the login.
- **`POLIS_JOBS_TRANSPORT`**, **`POLIS_JOBS_CA_FILE`**, **`POLIS_JOBS_HOST_ALLOWLIST`** are shared with the other job daemons, as for the math worker.

The label it follows is the one `math-python` writes (`MATH_PYTHON_ENV`, default `python`); it has no setting of its own. The default maximum capture is 4 MiB. The job deadline defaults to 900 seconds.

**Its login.** The math worker's, with the same two roles and nothing more; the program checks them when it starts and exits 2 on a login that holds more. It holds at most five connections, the math worker three: eight on a box that runs both. A deploy needs no more, because both old containers are gone before a new one starts. The login's `CONNECTION LIMIT 20` has room for twice that: a second Delphi box, or a replaced one while the server still holds the lost box's connections. Do not set it lower. A connection refused at the limit is tried again when a worker starts, but one refused during a job can end that job.

**The queue worker boxes** (see Large Memory Class) start `polis-jobs` with the whole env document. That daemon reads none of the settings named for this worker, so they can be on together; only the math worker's two cannot (see "Not together with the queue worker boxes" above).

**The deploy** follows the same steps as for the math worker. The hook reads the composed settings back before it starts the worker. It does not start it, names the settings that are wrong (never a value) and goes on with the deploy when the command or the switch is not this worker's; the conversation list is empty or is not numeric ids; a rule is missing or is not a JSON object that names its rule; the count of updates is not a whole number of at least 1; or the label, the queue env, the database URL, the transport, `DATABASE_URL` or a volume is what the math worker is refused for, except that the math worker may share the login and queue envs must be distinct. The names are the container's: `scores-worker.QUEUE_DATABASE_URL` is `POLIS_MATH_QUEUE_DATABASE_URL` in the env document, `scores-worker.QUEUE_ENV` is `POLIS_ROUTING_QUEUE_ENV`, and `scores-worker.POLIS_JOBS_ROUTING_MATH_ENV` is `MATH_PYTHON_ENV`. Ten seconds after the start the deploy log says whether the worker is up and logged in to its database, as for the math worker. Refusing one of the two leaves the other as it is, and neither ever fails a deploy; a value Compose cannot read does (see `POLIS_JOBS_ROUTING_RULES` above).

**Compatible builds share one queue env.** Any compatible claimant of the routing queue environment may finish a job; the common finish transaction rechecks that the chain is still active and advances `public.math_routing_latest` only on strictly greater order. Stop the old scores worker before starting a build that writes a new format.

**Resources.** One CPU, a 512 MiB memory ceiling, the lowest CPU weight and the highest OOM score. Measured on a document of 10,000 comments in 5 groups, a job took 0.25 seconds and the process peaked at 179 MB. It waits after its work on the database as the math worker does (`POLIS_JOBS_DATABASE_PACE`), asks every 30 seconds with nothing due, and refuses an update whose document the database cannot read, as the math worker does. It keeps nothing on the box: no volume, a read-only root. Its log lines (`polis_jobs math ...`, like the math worker's: `admitted routing_weights job`, then `notice sent`) go where every container's on that host go. It comes back after a restart of the box or of Docker, and a refused setting or login is tried again about once a minute, as for the math worker.

**On one machine.** Create the login as for the math worker, set `POLIS_JOBS_ROUTING_WORKER=1`, the conversation list, the rule and `POLIS_MATH_QUEUE_DATABASE_URL` in `.env`, and run `make start`. The rest of the math worker's paragraph holds here too.

**The first deployment of a release that carries this service must have it off; let that deployment succeed before turning it on,** for the math worker's reason: a release whose hook cannot remove a container it does not know fails when it is deployed with this one running. A release that carries the math worker's service removes it by its labels. Turning it off takes a deploy and deletes nothing.

### Stored comment weights

The scores worker can publish the weights from `math-python` under `stored-weights/1`. Start the worker alone with the settings above. Enable the vote reply separately. Both are off by default. This deployment leaves the next comment GET unchanged.

| Setting | Default | Use |
| --- | --- | --- |
| `POLIS_JOBS_ROUTING_WORKER`, `POLIS_JOBS_ROUTING_RULES` | off, empty | Enable the worker with the single canonical rule shown above, without a count policy. |
| `POLIS_JOBS_ROUTING_CONVERSATIONS`, `POLIS_JOBS_ROUTING_EVERY_UPDATES` | empty, every update | List the numeric conversation IDs and follow every update. |
| `MATH_ENV`, `MATH_PYTHON_ENV` | See worker settings above | Use the same math label on the web services and the worker. |
| `POLIS_API_POST_VOTES_STORED_WEIGHTS`, `POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE` | off, empty | Keep `postVotes` in `RUST_API_ROUTES` and `POLIS_API_POST_VOTES` enabled. Enable the stored draw with exactly the worker's rule text. |
| `POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS` | empty | List the corresponding public codes within `POLIS_API_POST_VOTES_CONVERSATIONS`. The check compares list sizes. Verify the mapping separately. |
| `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL` | empty | Use a passwordless primary URL for a dedicated member of `polis_routing_latest_reader`, with the usual API transport settings. |
| `POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE` | empty | The hook mounts the file read-only on the selected vote writer. Keep `routing_weights_password` in the database secret. |
| `POLIS_API_ROUTING_WEIGHTS_ENV` | empty | The deploy takes this and the worker's `QUEUE_ENV` from `POLIS_ROUTING_QUEUE_ENV`. Keep it distinct from `POLIS_MATH_QUEUE_ENV`. |
| `POLIS_API_ROUTING_PLAN_CACHE_BYTES` | empty | Supply a positive byte limit for the vote writer's loader. |
| `POLIS_API_ROUTING_MAX_STALE_SECS` | 60 seconds | Bound the time since the loader last verified the scores. |

If the settings are refused, the ordinary vote reply continues. To withdraw the reader, clear the vote reply's stored switch, rule, list and reader settings and redeploy. The hook removes the password file after replacing the web services. The worker can continue alone.

### Paired comment scores

The live vote reply and the next comment reply can draw from two columns of scores published together. Both are off by default. Use one settings record for the two web processes and the scores worker. Use the same exact text from `DivisiveGicParams::to_plain()` in `POLIS_JOBS_ROUTING_RULES` and each enabled reply’s `_RULE` setting. The worker and web services also read the older job line with a tab and `base-counts:lag-0` after the rule. Even a different spelling of a number can change the rule's identity.

This example comes from the library. It illustrates the format and selects no deployment values.

```json
{"rule":"divisive-gic/1","params":{"h":8,"a":1.0,"p":0.25,"o":0.5,"w":1.0,"m":49.0,"d":20,"alpha":0.5,"kappa":20.0,"e":1.0,"c":3.0,"b":0.15,"l":0.6,"s":1.0,"form":"rate","combine":"geomean","usual_rate":"current","k":10,"source_policy":"delphi-shadow","model":"ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384","early":"spread"},"terms":[]}
```

| Setting | Default | Use |
| --- | --- | --- |
| `POLIS_API_POST_VOTES_STORED_WEIGHTS`, `POLIS_API_NEXT_COMMENT_STORED_WEIGHTS` | empty, off | Set the vote switch to `1` for the writer's loader. Set the GET switch to `1` to enable its loader too. |
| `POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE`, `POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE` | empty | Use the same rule text for each enabled reply. |
| `POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS`, `POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_CONVERSATIONS` | empty | Use the same comma-separated codes in the same order, all within the current `POLIS_API_POST_VOTES_CONVERSATIONS`. Match them to the worker's numeric ids before deployment. |
| `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL` | empty | Passwordless primary URL for a dedicated member of `polis_routing_latest_reader`. The loader has its own connection in each web process. |
| `POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE` | empty | The deploy mounts a read-only file on the vote writer and, for a matching live GET, on the read service. Keep `routing_weights_password` in the database secret, outside the settings record. |
| `POLIS_API_ROUTING_WEIGHTS_ENV` | empty | The deploy sets this and the worker's `QUEUE_ENV` from `POLIS_ROUTING_QUEUE_ENV`. Keep it distinct from `POLIS_MATH_QUEUE_ENV`. |
| `POLIS_API_ROUTING_PLAN_CACHE_BYTES` | empty | Set a positive byte limit for each live loader. The paired deploy requires an explicit limit. |
| `POLIS_API_ROUTING_MAX_STALE_SECS` | empty, 60 seconds | Stop using the cache after this long without verification. Accepts 1 through 3600. |
| `POLIS_JOBS_ROUTING_SHADOW_ENV` | empty | Authorize the worker to read vectors from this source for the listed conversations. Empty gives no source. |
| `POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES` | unset, 4 MiB | Bound the worker's capture in bytes. Paired captures also have a fixed 4 MiB ceiling. |

Use the scores worker settings above with `POLIS_JOBS_ROUTING_WORKER=1` and `POLIS_JOBS_ROUTING_EVERY_UPDATES=1`. Web `MATH_ENV` must match `MATH_PYTHON_ENV` (default `python`, passed to the worker as `POLIS_JOBS_ROUTING_MATH_ENV`).

The three connection lines stay in the shared settings file. Both workers use `POLIS_MATH_QUEUE_DATABASE_URL`. The read service gets `POLIS_API_NEXT_COMMENT_DATABASE_URL` through its usual environment file. The third line, `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL`, names the routing reader's login.

**Which login to use.** With the web readers off, including when only the scores worker is on, `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL` can name the vote shadow's comparison login, a member of `polis_routing_reader` with its password in the URL. Before enabling paired vote replies, replace that value with the passwordless primary URL for the dedicated `polis_routing_latest_reader` login. The shadow still receives the configured URL. It never gets the paired reader's password file.

On each web deploy with the paired vote rule selected and a valid reader URL, the hook replaces the password file atomically in a directory accessible only to root on the host. Only the API user can read the mounted file in the container. If the rule is cleared, the password field is missing or the reader is withdrawn, the hook removes the old file after replacing the web services.

**The loader's login.** An administrator creates the login once and grants it membership only in the existing reader role. Substitute the login name, connection limit and password.

```sql
CREATE ROLE <reader> LOGIN CONNECTION LIMIT <n> PASSWORD '<password>';
GRANT polis_routing_latest_reader TO <reader>;
```

Allow one loader connection per live service per web box. With both services live, allow two per box and double that count during replacement, while PostgreSQL can still hold the previous connections. Set `POLIS_API_ROUTING_PLAN_CACHE_BYTES` to fit the vote writer's 256 MiB limit alongside its 64 MiB priorities cache and 1 MiB PCA cache. Leave room for requests, connections and the process itself.

**Which replies use the scores.** Keep `postVotes` in `RUST_API_ROUTES`, `POLIS_API_POST_VOTES=1` and the current writer list. The writer uses `POLIS_API_POST_VOTES_DATABASE_URL` from `DATABASE_URL`. For paired draws on vote replies alone, leave the three `POLIS_API_NEXT_COMMENT_STORED_WEIGHTS` settings empty. Neither the `nextComment` route nor `POLIS_API_NEXT_COMMENT_READS` is required for a vote reply.

For paired draws on GET too, select `nextComment`, set `POLIS_API_NEXT_COMMENT_READS=1` and supply its primary connection in `POLIS_API_NEXT_COMMENT_DATABASE_URL`. Set the GET switch, rule and list in the table to match the vote reply. Conversation lookup uses a separate pool with `READ_ONLY_DATABASE_URL` if present, otherwise the API connector. Participant checks, translation and topic choices still apply. A request handed back to Node never counts as a paired draw.

| Settings at deploy | Scores worker | Eligible replies |
| --- | --- | --- |
| Neither fleet configured | Off | Both use the ordinary weighted draw. |
| Scores only, including after clearing the web settings | Publishes scores | Both use the ordinary weighted draw. |
| Web only | Off | Each enabled loader can keep serving the last matching publication indefinitely while it can verify it. Without a verified publication, the reply uses the ordinary weighted draw. |
| Matching settings, vote reply only | Publishes scores | The vote reply can use the pair. GET keeps its previous behavior. |
| Matching settings, both replies enabled | Publishes scores | Both can use the pair once each loader has verified it. |
| Worker and web rule text, math labels or list sizes differ | Follows its own settings | The web services use the ordinary weighted draw. |
| Partial web settings, different reply rules or lists, or missing `routing_weights_password` | Follows its own settings | The affected services use the ordinary weighted draw. |

After the services start, deploy validation prints `<service>: routing settings ok` or `<service>: routing settings refused <reason>`. An older image, a check that cannot run or one that does not answer within the time limit gives `<service>: routing settings refused check_unavailable`. With neither stored weights nor paired scores configured, validation prints no routing line. The result never changes deployment success.

A missing password field gives `routing_reader_password_missing`. If the hook withholds the reader, for example because the URL includes a password, it skips writing the password and reports `routing_reader_withdrawn`.

Each affected web service logs `routing_weights_not_started` once at startup. Look for the same reason in deploy validation and under `postVotesStoredWeights.reason` or `nextCommentStoredWeights.reason` in `/health`. The existing checks on routes, writer switches and separation of comparison credentials still apply.

Until the loader verifies a matching pair, the reply uses the ordinary weighted draw. In each loader's health section, `paired` counts completed paired draws. `no_pair` includes conversations the worker does not list. The deploy can compare list sizes only, so check the mapping of codes to numeric ids separately. `different_rule_or_label_reads` counts reads that find another publication for the same conversation in the same queue when the requested one is absent. `diagnostic_failures` counts failed checks for those other publications.

**Rollback.** Clear the web switches, lists, rule text and reader settings, restore the previous routes and connections, and deploy the web services. Clear the scores worker at the same time or later. Stopping the worker alone leaves the last publication available. `POLIS_API_ROUTING_MAX_STALE_SECS` limits time since verification and places no limit on publication age. Restore the previous settings record before deploying an older hook.

### Large Memory Class

Off by default; nothing here changes behaviour until `MATH_CAPACITY_ROUTING=1`. The design is in [MATH_POLLER_DESIGN.md §7-§8](../delphi/docs/MATH_POLLER_DESIGN.md). Compose lists every setting explicitly (`math-python` has no `env_file`), so a value set in `.env` or the deployment env document reaches the container only through these lines.

There is no resident large worker. With routing on, a conversation the small poller's estimator says would not fit becomes one `math_rebuild` job of worker class `large` on the Postgres job queue (`polis-queue`, migrations 000019 and 000023 plus the `polis-queue/3` functions), inserted by `math-python` through the queue's SQL functions. The large box runs the `polis-jobs` daemon as a worker of class `large`; for each job it runs `scripts/math_poller.py --job` as a child, which computes exactly that conversation (a cold full-history rebuild under its own memory budget) and publishes it under the literal label `python-large`; `math-python` promotes the staged bundle into its own label.

| Service | Role | Label (`math_env`) and lock |
|---|---|---|
| `math-python` | small poller, the single writer of the served label; routes, enqueues, promotes | `MATH_PYTHON_ENV` (`python`) |
| the queue child (`math_poller.py --job`, under the daemon on the large box) | computes one conversation per job, writes only the staged label | `python-large` (its `MATH_ENV`, bound to the job's frame) |

- **`MATH_CAPACITY_ROUTING`** (`math-python`, default `0`) `1` sizes each cold touch before computing it and hands a conversation above `MATH_CAPACITY_ROUTE_FRACTION` (0.9; `MATH_CAPACITY_KEEP_FRACTION` 0.7 once routed) of the small compute capacity to the large class. A routed conversation is not computed by the small poller at all, so do not set it without the queue and a large box. `MATH_CAPACITY_RESIZE_S` (3600) bounds re-sizing; `MATH_CAPACITY_STATE_PATH` (unset) keeps the records across restarts.
- **`MATH_CAPACITY_QUEUE_DSN`**, **`MATH_CAPACITY_QUEUE_ENV`** (`math-python`, unset) the queue: a libpq DSN for a login that is a member of `polis_queue_executor` (the poller's publication path keeps `DATABASE_URL`; the queue login has no table access and is checked on every call), and the queue env namespace. Unset: routed conversations are not enqueued (logged at start). With them set, the capacity line's `large_demand` (queued + waiting jobs of class `large`) and `large_leased` (running) are the queue's counts (`pq_class_depth`, migration 000024); without them `large_demand` is the records' count and `large_leased` is null. `large_poisoned` counts routed conversations the queue refused as poisoned (their last three rebuild jobs died under this source commit); they are parked until a new deploy or a ruling. A staged bundle is promoted only on the receipt of the job that produced it (succeeded, finalized, its manifest naming the staged bundle), so without the queue nothing is promoted.
- **`MATH_CAPACITY_PROMOTE`** (`math-python`, default `0`; needs routing) promotes staged `python-large` bundles into `python`.
- **`MATH_CAPACITY_RESTAGE`** (`math-python`, unset) a 16-64 hex nonce that marks every routed conversation for one fresh job and promotion; remove it after use.
- **`MATH_CAPACITY_LARGE_BUDGET_MB`** (both, unset) the large class's budget; the queue child refuses a job (exit 2) when it exceeds 0.85 of its own memory limit.
- The staged label is the literal `python-large` on both sides, so no env document can point the hand-off at a served label; the child also refuses to run under `prod` or `python`, under the job's target label, or with the small poller's routing, promotion, restage or backfill settings in its environment.
- `MATH_CAPACITY_CLASS` is pinned to `small` on `math-python`; `large` refuses to start (the large class is a child, not a poller).

Deploy hooks: a box whose `/etc/app-info/service_type.txt` says `delphi-large` writes the readiness identity lines and starts no compose service here; its worker is the `polis-jobs` daemon of class `large`, whose service definition lands with the daemon. A `delphi` box is unchanged (`delphi` and `math-python`).

### Datadog Tracing (Delphi)

- **`DD_TRACE_ENABLED`** Set to `true` to start the Delphi job poller under `ddtrace-run` ([Dockerfile](../delphi/Dockerfile)); any other value, or unset, starts it with plain `python`. Compose forwards it to the `delphi` service with fallback `false` ([Compose:174](../docker-compose.yml#L174)). Turn it on only where a Datadog agent is reachable: without one the tracer logs a failed-send error and traceback on every flush. The `ddtrace` package stays in the image. The API server loads `dd-trace` in production independently ([index:10](../server/index.ts#L10)); that library also reads `DD_TRACE_ENABLED` from the server's env file, where unset means enabled.

### Deprecated

- **`ENCRYPTION_PASSWORD_00001`** (legacy) remains a config input, including the `LOGIN_CODE_PEPPER` fallback ([config:120](../server/src/config.ts#L120)); do not classify it as unread solely because it is in this historical section.

## Enabling Comment Translation

**Note:** This feature is optional.

We use Google to automatically translate submitted comments into the language of participants, as detected by the
browser's language.

1. Ensure the `client-participation` user interface is manually translated into participant language(s).
    - Noteworthy strings include: [`showTranslationButton`, `hideTranslationButton`,
      `thirdPartyTranslationDisclaimer`][translate-strings]

2. Click `Set up a project` button within the
   [Cloud Translation Quickstart Guide][gtranslate-quickstart].
    - Follow the wizard and download the JSON private key, aka credentials file.

3. Convert the file contents into a base64-encoded string. You can do this in many ways, including:
    - copying its contents into [a client-side base64 encoder web app][base64-encoder]
      (inspect the simple JS code), or
    - using your workstation terminal: `cat path/to/My-Project-abcdef0123456789.json | base64` (linux/mac)

4. Set **`GOOGLE_CREDENTIALS_BASE64`** in `.env`

5. Set `SHOULD_USE_TRANSLATION_API=true` in `.env`

translate strings can be found in: `client-participation/js/strings/en_us.js`

   [translate-strings]: /client-participation/js/strings/en_us.js
   [gtranslate-quickstart]: https://cloud.google.com/translate/docs/basic/setup-basic
   [base64-encoder]: https://codepen.io/bsngr/pen/awuDh

## Email Transports

The current sender uses AWS SES ([senders.ts:1](../server/src/email/senders.ts#L1)). `EMAIL_TRANSPORT_TYPES` and Mailgun names still have config reads, but that alone does not mean the current sender selects a Mailgun transport. Follow the sender implementation and the [service inventory](deployment-configuration.md).

Source-only server entry points that skip the build use the root `VERSION` read once at startup. Without generated metadata, `/api/v3/version` reports `<VERSION>+dev.unknown.unknown`, commit `unknown`, distance `null`, channel `development`, and source `unverified-archive`. Normal build, watch, and npm test entry points still generate and embed the build identity first.

### Embedding model selection by result environment

`DELPHI_EMBED_MODEL_BY_ENV` is an optional JSON object mapping each result
namespace to an exact model identity from `polis-jobs graph-registry`. Unset
preserves the full pipeline's existing selection and the shadow graph's granite
default. A setting for one namespace does not change another. In the full
pipeline an explicit mapping takes precedence over `SENTENCE_TRANSFORMER_MODEL`;
it must still match the offline directory's verified lock. A graph's model must
also be reported by its actual image before admission. Unknown names and absent
models refuse; there is no fallback to a different model. Installing another
model in an image never selects it. The current image carries one offline
embedding model; multiple models require a future image and corresponding
registry implementations before any setting can select them.

The deployment check validates the mapping's shape. The typed admission and
worker check the implementation and producing artifact schemas. Model selection
changes no historical result and enables no graph conversation list.

### Same-host graph executor and recovery

`DELPHI_SHADOW_GRAPH_ENABLED=1` selects the `delphi-shadow-graph` service on
Delphi deployments. For local Compose, enable the `delphi-shadow-graph` profile
as well as `delphi-shadow`. The conversation list still decides new admissions;
clearing it stops new graphs but leaves recovery active for retained state.
The default is disabled. No other service changes when this profile is off.

The graph executor runs as PID 1 in a private namespace, one graph step at a
time, offline with the same pinned model directory and lock. It receives
`DELPHI_EMBED_MODEL_BY_ENV` exactly as the scheduler does, which decides each
graph's model at admission; the deploy check refuses the two differing. Its named local
volume contains the attempt journal and a binding to `/etc/machine-id` from
that host. On a host without that file, create a persistent, unique host identity
file once, and name its absolute path in `DELPHI_SHADOW_GRAPH_HOST_ID_FILE`.
The file must already exist; never copy the identity together with the journal.
This is an operator-maintained host identity, not hardware attestation.
Retain the volume across container replacement. Never copy it to
another host or share it between hosts. The daemon refuses a journal bound to
another host, or old entries without that binding. Two daemons cannot hold the
same journal lock. On the same host, replacement of the PID 1 container kills
its namespace's processes; a host reboot kills the prior boot's processes.
A daemon restart in the same namespace needs both its recorded daemon and
child process group gone. A missing process-group record is not exit proof.
An entry written under another boot is confirmed only once its attempt's lease
has expired by database time (`graph_recovery` reason
`another_boot_lease_live` while it waits, `another_boot_lease_expired` when it
is confirmed). A copied identity file therefore does not confirm an attempt
whose original still renews its lease. It does confirm one whose original is
alive but has stopped renewing for longer than a lease (a paused container, a
stopped daemon, a frozen machine): writes stay fenced, so the cost is a false
exit record and the step computed twice. An honest reboot waits about one
lease with the defaults (`POLIS_JOBS_LEASE_SECONDS`, default 120), up to one
lease plus one reaper interval (`POLIS_JOBS_REAP_SECONDS`) when that is set
longer.

The deploy check of the executor's composed settings refuses the executor
alone: with an invalid setting the executor is not started, and the scheduler
is started with `DELPHI_SHADOW_GRAPH_CONVERSATIONS` composed blank (one more
Compose file, `docker-compose.shadow-graph-off.yml`, given to the shadow's
start only), so it admits no graph that nothing could claim; the
full-pipeline shadow still starts. The deploy says so in one line beginning
`Error:` that names the refused settings and that list, never a value. A
graph already in flight from an earlier deploy is still watched, as when the
list is cleared, and is let go if nothing claims it (below). A later deploy
with valid settings admits graphs again: at its first cycle when it deploys a
new commit; a deploy of the same commit (the usual way a setting is corrected)
first waits out any hold that a let-go started meanwhile.

A graph none of whose nodes is claimed within ten minutes (no executor
running, unstartable, crash-looping before its first claim) is cancelled and
let go (`graph_unclaimed`, with the reason, the count of graphs let go in a
row in that env and the hold that follows), so the full-pipeline shadow waits
minutes, not the job deadline. A graph found cancelled with no node ever
claimed, or past the job deadline with none claimed, is let go the same way
(reason `cancelled_unclaimed`). The ten minutes are a constant
(`UNCLAIMED_DEADLINE` in `queue-rs/src/shadow/graph.rs`), not a setting: a
running executor claims within one of its polls (`POLIS_JOBS_POLL_SECONDS`,
default 5), and the deploy pulls every image before starting anything and
starts the executor before the shadow, so on a deploy the executor is never
still being pulled when a graph is admitted. Where it is slower than ten
minutes to start (an image still being pulled or built by a local
`docker compose up`, a slow host, a scheduler restarted with an old graph in
flight), that graph is let go and admitted again, as below; nothing is lost.

After a let-go no graph is admitted in that env for an hour, doubling with
each let-go in a row up to a day (`UNCLAIMED_HOLD`, `UNCLAIMED_HOLD_MAX`),
or until the next code version, whichever is first; the scheduler says so
once per hold (`graph_admission_held`, reason `graph_unclaimed`, with the
count, the seconds until it resumes and the let-go graphs' ids). The code
version is `DELPHI_SHADOW_CODE_VERSION`, which the deploy hook sets to the
deployed commit: a deploy of a new commit ends a hold at once, and a restart
or a deploy of the same commit does not. The full-pipeline shadow goes on
throughout. When the hold ends, the conversation let go is admitted again,
though nothing about it changed, as a new graph: its admission key names the
let-go graph (`graph_admitted` with `after_let_go`). A claim on any graph
the scheduler watches in that env resets the count
(`graph_unclaimed_cleared`): one seen while the graph runs (a graph admitted
after the hold, or the let-go graph itself when an executor's claim lands
before its cancel, which then loses and that node runs), or one on record
when the graph ends cancelled (the claim landed and the cancel still won).
Nothing else resets the count; a new code version ends the hold but keeps
the count. A let-go graph whose cancel raced an executor's claim, either way,
is admitted again at once as a new graph, with no hold: the cancel was the
scheduler's own and the claim proves an executor exists, so the conversation
is not skipped (`graph_let_go_raced`, with the graph id and the
conversation's position in `DELPHI_SHADOW_GRAPH_CONVERSATIONS`, never its
code). If the node the executor claimed died before the next poll, that is an
ordinary failure instead (below). The hold, the count and the
let-go graphs are kept in the scheduler state (`graph_unclaimed`), so a
restart keeps them. Each graph admitted again adds its rows to the database,
as any graph does, and counts against the shadow's storage budget.

The state keeps, per conversation, only the last graph let go, for at most
256 conversations per env; the database keeps every graph. When the state
does not name a snapshot's last let-go graph (the state file was lost, the
conversation's entry was dropped from the 256, or the snapshot changed, was
let go, and came back), the admission reads that graph from the database and
names it in its key (`graph_let_go_recovered`, with the count): it is a new
graph at once, not each cancelled graph of the chain answered and let go
again with one hold per link. With no state for the env at all (a lost state
file) the count of let-gos in a row is the database's too (the env's newest
graphs, while each had every node cancelled and none ever claimed, stopping
at the first claimed one), and no hold is in force until the next let-go, as
after a new code version: the build that let the last one go is not known.

A graph cancelled after an executor claimed it, when the cancel was not the
scheduler's own let-go, follows one rule: one whose claimed node was cancelled
by a person, or at the job deadline while it ran, in a graph the scheduler
watched. The same rule applies to a fully cancelled graph with a claim on
record that the scheduler finds only in the database, with no record of it
in its state (a lost state file, or a snapshot that changed and came back).
That includes the scheduler's own let-go whose cancel raced a claim, once the
state that knew it was lost: the database cannot tell it from a person's
cancel, so it is treated as one. The scheduler writes one line on standard error
beginning `Error:` that names the graph, the conversation's position in
`DELPHI_SHADOW_GRAPH_CONVERSATIONS` ("entry 2", counting each code once, as
the list's parser names an entry it refuses) and the reason,
`cancelled_after_claim`; never the conversation's code, which is its address
(anyone holding it can open the conversation, and while it is open vote and
comment in it), and both of the scheduler's output streams go to the same
log. The graph is counted failed; its snapshot is not admitted again until it
changes; and no graph env is held, so every other listed conversation goes
on at once. No hold, because the hold exists for a graph nobody claimed and a
claim proves an executor exists, and because one conversation must not hold
up every other; no retry, because a person's cancel should stand and a graph
cancelled at the job deadline would most likely overrun it again. A graph
whose node died (`dead`) and whose remaining nodes the scheduler then
cancelled, a let-go whose claimed node died included, is an ordinary
failure: counted failed, not admitted again until its snapshot changes, no
hold, and no such line (the node's own line says it died).

Publication of a finished graph is tried once per poll, up to three times,
the count kept in the scheduler state; a transient failure keeps the graph
(`graph_publish_retry`). A graph whose publication is given up
(`graph_publish_failed`) is not taken up again by recovery, and its snapshot
is not remembered as seen: when a later build or a change reconsiders the
conversation, the same snapshot's admission answers with that graph if the
graph's specification is unchanged (the same stage code, runtime, models and
expected generation), and then only its publication runs again. A build that
changes any of those admits a new graph, and all its steps run again.

The scheduler cancels overdue graphs at `DELPHI_SHADOW_JOB_DEADLINE_SECONDS`
(default 14400). It keeps their scopes held and polls recovery in the background;
other conversations may resume full-pipeline work. The same conversation stays
excluded while its graph scope is held. A lost host or volume cannot supply exit
proof: `graph_recovery_pending` means just that, never successful recovery.
While any graph is deferred no new graph is admitted, in any graph env; the
scheduler says so once, with the deferred graphs' ids
(`graph_admission_held`, reason `graph_deferred`).
Database recovery errors stop admissions until the database can be read again.

The default ceilings are 16 GiB for the full-pipeline daemon, 6 GiB for the graph
executor (`DELPHI_SHADOW_GRAPH_CONTAINER_MEMORY`), and 256 MiB for the scheduler:
22.25 GiB total, plus math, database, web services and the operating system.
Resident memory in both daemons counts even when admissions are serial. Recovery
may overlap an unknown old graph with work for another conversation; provision
for both ceilings. Each daemon has a 2-CPU cap by default; the graph executor's
setting is `DELPHI_SHADOW_GRAPH_CONTAINER_CPUS`. CPU weight and OOM priority make
this optional work yield first; they do not reserve capacity for participation.

One small machine (a laptop running everything under Compose) must hold
whatever runs at once. The ceilings are ceilings, not reservations, but
together with the database, the math engine, the web services and the
operating system they should fit the machine: the full-pipeline daemon's is
`DELPHI_SHADOW_CONTAINER_MEMORY` (`delphi-shadow`, default `16g`), the graph
executor's `DELPHI_SHADOW_GRAPH_CONTAINER_MEMORY` (`delphi-shadow-graph`,
default `6g`), and the scheduler's a fixed 256 MiB. The graph executor is
optional: with `DELPHI_SHADOW_GRAPH_ENABLED` unset on a deployment, or the
`delphi-shadow-graph` profile off under local Compose, and
`DELPHI_SHADOW_GRAPH_CONVERSATIONS` empty, it does not run and its ceiling
does not apply; leave it off unless both ceilings fit. Under Docker Desktop
on macOS a bind mount resolves on macOS itself, which has no
`/etc/machine-id` for the executor's host identity: create a persistent,
unique file once and name its absolute path in
`DELPHI_SHADOW_GRAPH_HOST_ID_FILE`, or the executor does not start. (Under
Colima the bind resolves inside its Linux VM, which has one.) What was
measured, with `delphi/tests/shadow/graph_stage_memory.py`: each graph
stage's peak resident memory, each stage run alone in a fresh container of
the Delphi test image, on the 316 comments of the public biodiversity
conversation in `delphi/real_data`, under 2 CPUs and the executor's thread
settings, with the embeddings table on (linux/arm64 under Colima on an Apple
M4 Pro): 2.24 GiB for `graph_embed`, 0.85 GiB for `graph_cluster`, 0.18 GiB
for `graph_topics` and 23 MiB for `graph_narrative`. The executor's own
daemon is not in those figures, and larger conversations (admission allows
up to 2,000 comments) were not measured. The full-pipeline daemon was not
measured here at all: size `DELPHI_SHADOW_CONTAINER_MEMORY` by measuring it
on the conversations it will run.

State written by the previous release loads with empty recovery fields. When no
graph has been enabled, state serialization and full-pipeline behavior are
unchanged. Before rolling back, drain every graph, including deferred graphs,
and verify its scope was released. Older schedulers ignore the new deferred
fields and cannot enforce those exclusions. They also ignore the publication
count and the given-up publications, so they may try a given-up graph's
publication again, and they ignore the graphs let go as unclaimed, so they
neither hold admission after one nor admit its unchanged conversation again.
Do not remove scheduler state or a
journal to force progress.

- **`POLIS_API_DELPHI_BLOCS_READS`** defaults off; only `1` enables the stored
  blocs reader. It requires **`POLIS_API_DELPHI_BLOCS_DATABASE_URL`** for its own
  read-only two-connection pool and `POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV`.
  The optional nginx selector is `delphiBlocs`. The `/blocs_preview/<report id>`
  page uses the topic-report static build. On a managed deploy the hook takes
  the blocs login from the fetched settings and supplies it only to the main
  API for this route. The login needs permission to execute
  `pd_blocs_metadata(text, uuid)` in addition to reading published results.
  If the selector and switch disagree, the login is missing or reused, or
  the API cannot construct its connector, the hook disables blocs reads and
  removes `delphiBlocs` for that deployment. Other routes keep their selectors.
