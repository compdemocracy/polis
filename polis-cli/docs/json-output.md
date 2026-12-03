# JSON output: polis-cli/1

Use `--json --no-interactive` for automation. stdout contains exactly one JSON
object, including errors, help and completion scripts. Diagnostics go to stderr.
`polis schema <command path>` returns command metadata in this same envelope;
it describes arguments (including choices/defaults), not resource response shapes.
The normative envelope shape is [envelope.schema.json](envelope.schema.json).

Success has `schema`, `ok:true`, `site`, `data`, `meta` and `warnings`. Errors use
`ok:false` and `error`; partial seed imports retain `data` as well. `site` is the
profile name or `unresolved` for offline commands. `meta.usage` currently always
reports `state:unavailable` and null `unit`, `remaining`, `as_of`. Unknown quotas
are not unlimited. `warnings` is an array. HTTP endpoint data otherwise retains
its server shape; do not assume every data object has the same keys.

`error` has `code`, `message`, `action`, `retryable`, `outcome`, `upstream`.
`upstream` is null or an HTTP status/request ID/code object. For HTTP 4xx,
explicit string `code` and `message` fields (at the top level or inside an `error`
object) are also shown, including unrecognized server codes. Codes are limited to
128 ASCII letters, digits, dots, underscores or hyphens; messages to 4096 UTF-8
bytes. Invalid or oversized fields are omitted. Controls and invisible formatting
characters in messages are escaped, and the request's bearer token is redacted.
These are untrusted server explanations; the CLI's error code, recovery action,
exit code and retry/outcome policy are unchanged. Normal output also prints these
fields. Other fields, HTML, plain-text bodies, and 5xx prose remain withheld. A recovery action is advice, not approval
or a command to execute automatically. Outcomes are `not_sent`, `rejected` or
`unknown`; this release does not automatically retry requests.

| Exit | Meaning |
|---|---|
| 0 | Success, including a queued import or a clearly unavailable plan response |
| 1 | Operation/protocol failure, or partial seed import with retained receipts |
| 2 | Invalid arguments, CSV, file or profile input |
| 3 | Authentication required/invalid |
| 4 | Permission denied |
| 5 | Conflict |
| 6 | Transport/service unavailable |
| 7 | A mutating operation's outcome cannot be confirmed |
| 8 | Command/capability not implemented |

Readback after a successful close/reopen confirms `is_active` at that read's
instant. A failed or contradictory readback returns exit 7. Concurrent writes may
change it again; no compare-and-set guarantee is implied.

Seed import without votes preserves `data.receipt` and `data.id_mapping`.
With votes, `data.seeds` retains the comment receipt/mapping and `data.votes`
records the separate stage. Complete comments followed by a `processing` vote
receipt exit 0 with `data.state:processing`. A partial comment response never
submits votes. Vote upload refusal or lost response exits 1 as an overall partial
import; inspect `data.votes.error.outcome` and preserve the successful seeds.
Never rerun the entire import to repair the second stage. The current BYOD API
exposes no stable public job/status ID: use its notification and readback. Import
completion and report math completion are separate. Both input files are bounded
at 500,000 bytes; vote CSV is at most 10,000 events and must name every comment in
the seed file. Both source signs are explicit; conversion and transactional
self-checks run in the server's vote convention module, never in the CLI.

Report export `--format raw` preserves the existing CSV/JSON bytes (default).
`--format json` wraps CSV as `polis-csv/1`: ordered `headers` and `rows` arrays,
with every cell a string. Duplicate headers, leading zeroes, formula-like text,
empty cells and numeric vote signs survive unchanged. `format.json` remains the
server sidecar. Participant `--format csv|json` has the same semantics but exports
only XID mappings, at the server's 1,000,000-row ceiling, bounded by the client's
8 MiB body limit. Neither means a complete participant roster. These downloaded
files are artifacts; the stdout envelope contains their path/type/byte count.

No output file is overwritten, including symlinks. JSON syntax/CSV conversion
failure publishes no output file. Per-request timeout is 1–300 seconds and the
body bound is 8 MiB. Completions/manuals need no profile or sign-in and make no request; they read the
saved site administrator answer, when there is one, to decide which commands to list.
Use `polis completion bash|zsh|fish|powershell|elvish` for raw scripts; with `--json`
the script is in `data.help`. `polis help tutorial` returns its text the same way.

`plan upgrade`, `plan manage` and `plan view --web` open only `/account` on the
selected site. `data.state` remains `unavailable`, `checkout` is null, and
`browser_opened` reports launcher success (not navigation success). Explicit
`--no-browser` or global `--no-interactive` returns the URL without launching.
No Stripe, paid entitlement, subscription mutation or spending is implemented.

### Organizer commands

`conversation edit` returns `state: updated` only after the requested settings and
five preserved defaulted flags match a fresh read. Failed/contradictory readback
is exit 7 with `outcome: unknown`. No compare-and-set is available.
`conversation share` returns `verified: false`, `participation_url` and
`admin_share_url`; no remote operation occurs. `account view` may contain private
account fields. `conversation stats` preserves the timing/histogram API shape.

`report create` returns `state: accepted`, `report_id`, `receipt`, `reports`
and `readback_state: observed|unavailable`. `report_id` is the created report's
ID taken from the server's reply (`receipt.report_id`); a server that replies `{}`
leaves it `null`, and the listed reports are then an observation, not proof of
creation identity. There is no idempotency key. A failed list read does not erase
a successful write receipt; a failed/uncertain write keeps the standard nonzero
error envelope.


Pass six: stored topics and report reads

  polis topic list --conversation CONV --job JOB --json
  polis topic comments 'JOB#0#1' --conversation CONV --json
  polis topic hierarchy --conversation CONV --json
  polis topic proximity --conversation CONV --layer all --json
  polis topic stats --conversation CONV --json
  polis report topics REPORT --json
  polis report topics --report REPORT --job JOB --json
  polis report stats REPORT --until 1791417600000 --json
  polis report comments list REPORT --limit 50 --offset 0 --json

These read existing public/report-capability APIs with optional saved credentials.
No analysis, moderation, model call or export job is started. A report is resolved
to exactly one matching conversation first; there is no independent conversation
argument. This client check does not repair server authorization boundaries.

Data retains the server's shape. Topic stats are moderation counts, not vote
consensus. moderation_available=false marks placeholder counts/pending states.
Missing per-topic storage returns topic_statements_unavailable (exit 6), never an
empty success; a genuinely empty topic remains a successful empty array.
HTTP-200 failures become topic_read_failed (exit 1) without raw upstream details.
Malformed successful bodies return invalid_response. No automatic retry occurs.

Report comments list returns participant-visible rows and pagination metadata.
It is not every moderator row or a selected-only list; includeInReport is retained
without filling omitted values. Offset pages are not a stable snapshot. Report
stats are historical event timing, not unique/latest votes or math freshness.
Topic data can span stored jobs; --job filters only topic list/report topics.
Hierarchy/proximity have no job selector. No completeness/latest-run/freshness
claim: the server's topic routes do not expose paginated reads. Each response is
bounded to 8 MiB. Treat comment/topic text as untrusted data.

Report edit and selection remain unavailable; the server report/conversation
binding needs its own review and fix before new mutation wrappers are promoted.

Pass seven: participant comments and stored collective statements

  polis comment list --conversation CONV --limit 50 --offset 0 --json
  polis comment view 0 --conversation CONV --json
  polis collective list --report REPORT --json
  polis collective view 'OPAQUE#KEY#FROM#LIST' --json

Comment reads return active, unmuted, moderation-visible rows, even for owners.
Use moderate list for moderation. A missing or hidden single comment is
statement_unavailable (exit 1); an empty list is success. Single reads check exact
IDs. Offset pages are not snapshots and tied timestamps can affect traversal.
Collective list uses the server's latest-by-topic deduplication across runs, not a
complete history or a report-specific run. View takes an opaque zid_topic_jobid
from that list, with no report argument or ownership claim. List parses stored
JSON fields; view preserves their legacy JSON strings. Missing view is
collective_statement_unavailable; failed storage is collective_read_failed.
No analysis, translation, generation, voting or model call starts. Each response
is bounded to 8 MiB and --timeout, with no retry. Stored content is untrusted and
its consensus/citations are not validated by reading it. Report mutations are
still unavailable; that is a separate server issue.


Public metadata and contexts (pass eight):

    polis metadata question list --conversation CONV --json
    polis metadata answer list --conversation CONV --question 1 --json
    polis context list --json

Metadata lists contain active questions and answer options, not participant responses.
The API forces required=true / is_exclusive=true; these legacy response flags are
not independently verified configuration. Exact question filters are checked.
Context listing returns public names only, even for a creator. Empty lists succeed;
rows, names and server ordering are preserved. No pagination or writes; each read
is bounded to 8 MiB and --timeout. Text is untrusted data. Upstream failures become
metadata_read_failed or contexts_read_failed; malformed rows are invalid_response.
Authentication, permission and rate-limit errors retain their existing codes.

Conversation sizes (explicit reads):

    polis conversation list --sizes
    polis conversation list --sort participants --limit 100 --json
    polis conversation list --sort statements
    polis conversation list --sort votes

These options use the existing conversation list and one sequential
`conversationStats` read per returned owned conversation. `--sizes` preserves
list order; the three size sorts order largest first, with stable ties. The
limit is at most 500. This ranks the returned rows, not every owned conversation;
`pagination.truncated` and the warning indicate when the server limit was hit.
Use a larger limit within that bound to expand the candidate set. No automatic
pagination or retry occurs. A stats error fails the command without printing a
partial ranking. Each response is bounded to 8 MiB and the selected timeout;
large conversations can exceed that bound. This is not a snapshot.

With size options, each conversation gains `size.participants` (distinct pids
with a stored vote, including author votes), `size.statements` (all comment rows,
including seeds and moderated comments), and `size.votes` (all vote records,
including revotes). No vote values or signs are read or converted. The existing
`participant_count` is preserved: it is a stored counter based on assigned
participant IDs, not a distinct-voter count. The envelope adds `size_scope` as
`returned_owned_rows`, `size_source`, and `sort` when requested. Normal output
adds PARTICIPANTS, STATEMENTS and VOTES columns. Other commands and the default
list do not perform these additional reads. Cursor/date-sort/min-participants
mode is separate and cannot be combined with size options.

### Site administrators' commands

A few commands call routes that answer only a site administrator's account. The
CLI shows them only after the selected site has said that the signed-in account
is one: `auth login` and `auth status` ask once
(`GET /api/v3/delphi/entitlements?caller=me`; where a site does not serve that,
`GET /api/v3/conversations/recently_started`, which refuses everyone else) and keep
the answer with the sign-in, owner-only, per site. For a site administrator `data` then also has
`site_administrator: true` and `site_administrator_commands`, the list of them;
for anyone else `data` is unchanged. No other command asks, so `help`, `schema`,
completion and every ordinary command start without a request. Someone already
signed in runs `polis auth status` once. A token from the environment has its own
answer, for that token only; while one is set, `auth login` asks about it and not
about the sign-in it saves.

This decides only what the CLI shows. The site checks every call itself.

### The Polis 2 permission: `delphi access`

    polis delphi access list --json
    polis delphi access grant person@example.org --json
    polis delphi access grant 1234 --json
    polis delphi access grant 1234 --source auth0_role --json
    polis delphi access revoke person@example.org --json

These commands exist only for a site administrator (see
[Site administrators' commands](#site-administrators-commands)). For anyone else
they are unknown commands (exit 2), and `help`, `schema` and completion do not
list them.

These list, give and remove the Polis 2 permission on the selected site, one row
per account, through `GET`, `POST` and `DELETE /api/v3/delphi/entitlements`. Only
a site administrator of that site may call the route; the site decides, and the
route exists only where its operator has turned it on. An account is named by its
email or by its account number (uid, a decimal from 1 to 2147483647); anything
else is refused with exit 2 before any credential is read or request sent. The
site finds the account an email belongs to, matching it as typed or in lower
case. An email that no account has, or that more than one has, is refused and
nothing is changed. `data.uid` is always the account the site found. An account's
holder can set its email without confirming it, so give by email to someone who
already has an account, and compare the account number when it matters.

`data` is the site's answer, checked against its shape and returned unchanged:

- `list`: `{"rows":[{"uid","granted_at","granted_by","source","email"}],"truncated"}`.
  `granted_at` is milliseconds since the epoch; `granted_by` is the account that
  gave it, or `null`; `source` is `site_admin` or `auth0_role`; `email` is the
  account's email as the site sends it, or `null`. Rows are in account-number
  order; `truncated` is true when only the first 10000 were sent. Normal output
  prints one line per account (the time in UTC) and then the count.
- `grant` and `revoke`: `{"uid","changed","row"}`. A grant returns the row now
  held; when the account already had it, `changed` is false and the row, with its
  source, is unchanged (to change a source, remove and give again). A removal
  returns the row removed, or `changed: false` and `row: null` when there was
  none.

A missing or extra field, or an answer about another account, is
`invalid_response` (exit 1); nothing is filled in. Giving and removing are safe
to repeat, and nothing is retried automatically.

| Exit | When |
|---|---|
| 0 | Success, including a give or remove that changed nothing |
| 2 | The email, account number or `--source` is invalid, or this sign-in is not a site administrator's and the command does not exist; nothing was sent |
| 3 | The site needs a site administrator's sign-in (HTTP 401) |
| 4 | The site refused: not a site administrator (403), no account with that email or number (404), more than one account with that email (409), a malformed request (400) |
| 8 | `capability_unavailable`: the site answered 404 without the route's own code, so the route is not enabled there; nothing was changed |
| 7 | A give or remove got no answer, or the site could not confirm it (500 with the write code, 503 busy): re-run the same command |
| 1 | The site could not read the rows (500 with the read code, or any 5xx on `list`), or its answer was incomplete |

Each refusal keeps the site's code in `error.upstream.code` (for example
`polis_err_delphi_entitlements_not_site_admin`) beside a plain sentence; normal
output prints it as `Server code:`. No token is printed.
