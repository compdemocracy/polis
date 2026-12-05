# polis-topic-map: the data behind the first-party topic map

The topic map shows a conversation's comments placed by what they say (each
comment's UMAP position from a Delphi run), grouped into topics at several
levels (EVoC clusters), with each topic's name. Today the Delphi pipeline draws
it with the Python library datamapplot, as one HTML page per level. This crate
is the first half of a replacement: it computes, once per run, everything about
the map that depends only on the run, and writes it as one JSON document that a
browser component draws. Nothing in Polis calls it yet: it adds no route, no
pipeline stage and no stored data.

## What it reads

The three things a Delphi run stores for the map, in the JSON shapes two
existing server routes return them in (only the shapes: the crate reads files
or values it is given, never a route):

- `GET /api/v3/topicMod/proximity?layer_id=all`: for every comment, its id, its
  UMAP position (x, y) and its cluster at every layer (-1 for none).
- `GET /api/v3/delphi`: the topic names of each run, by layer and cluster. When
  there are several runs, the newest (by `created_at`) is used, as the report
  does.
- Optionally, the comment texts, as a JSON object of comment id to text.

## What it writes

One document, schema `polis-topic-map/1`:

- `schema`, `title`, `attribution`, and `run` (the run's job id, topic model and
  time).
- `bounds`: the box the first view is fitted to, and `pointRadius`: the size of
  every point.
- `levels`: for each level, how many topics it has, how many comments are in no
  topic, and which of datamapplot's two palettes it uses (the one built on the
  colour map CET-C2s when a level has more than 50 labels, counting the comments
  in no topic as one, which is Delphi's rule).
- `topics`: for every topic at every level, its id (`level_cluster`), name, how
  many comments it holds, where its label sits and how much it weighs (the
  fourth root of the count), the coarser topic that holds most of its comments
  and what share that is, and its colours: the topic colour and the darker label
  colour, once for its own level's map and once for a map of every level
  together.
- `points`: for every comment, its id, its position on the map, its topic at
  every level (an index into `topics`, or -1) and its hover text
  (`Comment <id>: <text>`, with the text empty when none was given).

The rules for the map's standard size, the first view, the point radius, the
label positions and weights, and both palettes are ported from datamapplot
0.6.4, including two slips in its angle window that decide the colours maps have
today (`src/palette.rs` says which). The colour space is CIECAM02, written from
the published model (`src/ciecam02.rs`). What the browser does with the document
(projection to pixels, label sizes and wrapping, which labels give way to which)
is not in this crate.

## As a library

```rust
let data: polis_topic_map::MapData =
    polis_topic_map::build(proximity, topics, &comments, title, attribution)?;
let json = serde_json::to_string(&data)?;
```

`build` takes the two route bodies (`Proximity`, `Topics`), the comment texts
(`BTreeMap<String, String>`, comment id to text; empty for none), a title and an
attribution, and returns the document or a message saying why it could not (no
positions, no topic names, no cluster layers).

## As a command

```sh
polis-topic-map data --proximity FILE --topics FILE [--comments FILE] \
  --title TEXT [--attribution TEXT] --out FILE
polis-topic-map page --template FILE --out FILE \
  [--text NAME=FILE]... [--script NAME=FILE]... [--base64 NAME=FILE]...
```

`data` writes the document. `page` fills each `{{{NAME}}}` slot of an HTML
template with a file's text (`--text`), with a file's text made safe inside a
script element (`--script`), or with a file's bytes in base64 (`--base64`), to
make a page that fetches nothing. No template is in this crate.

## Tests

From the repository root, formatting, clippy and every test, as hosted CI runs
them:

```sh
make check-polis-topic-map
```

or only the tests, from `queue-rs/`:

```sh
cargo test --locked -p polis-topic-map
```

They need the pinned Rust toolchain and nothing else: no database, no network,
no Docker.

- `tests/datamapplot_parity.rs` holds the port to what datamapplot 0.6.4 itself
  computed for the same runs (`tests/fixtures/<set>/expected.json`): the colour
  space against colorspacious (to 1e-9 from JCh to sRGB, 1e-7 back); the
  standard size, the first view and the
  point radius; the position, weight and both colours of every label of every
  level; the map of every level together, point by point; and that the document
  holds every comment and a tree.
- `tests/document_recording.rs` holds the whole document to a recorded length
  and SHA-256 for each fixture, from the library and from the command. The
  recorded values are what the prototype this crate came from wrote for the same
  inputs.

## The public fixtures

`tests/fixtures/bg2050` and `tests/fixtures/biodiversity` are a Delphi run over
two public conversations from `compdemocracy/openData` (CC BY 4.0):
`bg2050-volunteers` (3,948 comments, four levels) and
`scoop-hivemind.biodiversity` (154 comments, two levels). Each has
`proximity.json` and `topics.json` (the run, in the two routes' shapes) and
`expected.json` (datamapplot's own values). They hold comment ids, positions,
clusters and topic names; no comment text and no vote. The topic names were
written by a small local model (qwen2.5:1.5b) and are not the names pol.is
shows. Licences and attributions: `NOTICE`.

## Topic report numbers (off by default)

`polis-topic-map report-numbers-admit --env ENV --job ID --conversation ZID
--math-env ENV` captures one conversation's numbers and admits an existing
`delphi_derived` job. It returns `switched_off` unless
`POLIS_JOBS_TOPIC_REPORT_NUMBERS=1`. No scheduler calls it and no deployment
setting enables it. The source must be a succeeded run of the same conversation
with its own stored topic-map document.

The atom is the exact `polis-topic-report.inputs/1` snapshot, kept as exact bytes in
`math_job_inputs`, with its SHA-256 in `config_effective.derived.atom`. The
queue inline frame carries only the digest, so it stays within its 2 KiB URI
limit. The admission function stores the input and admits the job in one
transaction. A guard keeps report input bytes immutable, including after their jobs are
removed; future input retention must explicitly account for these snapshots. The job's key binds that atom,
its source run, environment, conversation and operation version. Repeating
admission of the same specification returns the same job. A new capture includes
a new read time and is a new job. The derived graph records the source job and
its output digest. The selector calls the shared `numbers::work_out` with
`Rule::PRODUCT`; retries read the stored atom, so later votes, moderation, math
or comment edits cannot change the output. A changed calculation requires a new
operation version.

The existing `derived-worker` writes only `Delphi_TopicReport`, in its own batch,
using fenced put, seal and finalize. Its codec key is `(conversation_id, part)`.
`document` has `body` S containing compact `polis-topic-report/1` JSON; `sha256`
has `body` S containing the digest of those exact document bytes. Both rows have
`job_id` S naming the producing job; `report.run.job_id` names the topic run.
There are no narratives, statements or group prose. The document's
`numbers_sha256()` remains the digest that future text jobs must name.

Storage and read permissions ship in release migrations 000055–000057.
The family adds one catalog row; the input migration adds two restricted access
functions and an immutability trigger on existing tables; the role grants read
access to the required conversation, comment, vote, `math_main` and
`math_bidtopid` columns. The role is NOLOGIN; no login, membership or credentials
are provisioned. The job remains off. Their separate manual down files refuse
to remove inputs or a family still needed by stored jobs or results. The reader
down refuses unexpected dependencies, including grants in another database.
See [migration locking and reversal](../../docs/migrations.md#topic-report-storage).

Admission requires `POLIS_TOPIC_REPORT_READ_DATABASE_URL` and optionally
`POLIS_TOPIC_REPORT_READ_PASSWORD_FILE`; neither falls back to the queue login.
The existing queue transport/TLS settings apply. Use a dedicated read login and
prefer a read replica. Capture uses one read-only repeatable-read transaction,
with a 2-second statement timeout, 200-ms lock timeout and 30-second connection
deadline. It takes only ACCESS SHARE, never row locks. This is a background
process with its own connection; no participation route, pool, CPU worker or
request queue waits for it. The connection closes before calculation and queue
admission. Votes and comments committed during capture continue normally.

The derived worker also releases its claim session before reading inputs and
closes the input reader before calculation. Heartbeats open a session only for
each bounded renewal call and release it before waiting again. Publication
opens a fresh queue session and retains the existing lease fence. Retries read
the PostgreSQL snapshot again, including after the worker process exits.

All current participant-visible comments are counted, including comments outside
the topic run's clusters; each topic is restricted to comments still visible.
Strict moderation, inactive and muted comments follow the existing selection
module. Totals include all voters, including those without a math group.
Group membership and representative comments come from a coherent math/bid-to-
participant generation, while all vote counts and importance come from the same
current snapshot. Storage votes are decoded through the shared convention module.
Only the latest `(participant, comment)` answer counts. Tied timestamps prefer an
importance mark as the importance route does; conflicting answers still tied
refuse the report instead of guessing. Corrupt vote values also refuse only the
report. No participation request is rejected.

Bounds: 10,000 comments read, 1,000,000 latest vote rows, 4 MiB per math document,
512 KiB of comment text per captured conversation, 16,384 comment/group
count cells, 512 KiB per input atom and 1 MiB per result codec row. Oversized reports fail
without publishing a partial result. No input or job state depends on disk.

Checks are part of the existing package checks: `cargo test --locked -p
polis-topic-map`, both clippy modes in `ci/local/polis-topic-map.sh`, and
`cargo test --locked -p polis-topic-map --features db-tests --test
from_run_database` with an isolated PostgreSQL 17 cluster. The database test
checks same-snapshot counts, permissions, migration reversal checks, admission reuse,
and a worker restart after put.

## Optional report text

`report-text-admit --env ENV --job NUMBERS_JOB --conversation ZID --kind groups`
requests a group description from a completed numbers snapshot. Use
`--kind narrative --topic TOPIC` for a chosen topic, then
`--kind statement --topic TOPIC` after that narrative succeeds. The graph links
numbers to narratives and narratives to statements. Each text still names the
exact numbers digest; none reads live votes or starts a new capture. Report
reads, dated versions and stale badges never admit jobs or call a model.

Admission and execution require `POLIS_JOBS_TOPIC_REPORT_TEXT=1`, a dedicated
`POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY`, and a positive
`POLIS_TOPIC_REPORT_TEXT_CAP_MICRO_USD` (millionths of a dollar; `50000000` is
$50 and the largest accepted value). All are unset by default. Set a matching
hard limit on the key's provider workspace as well. The key is separate from
naming's key and never falls back to the Bedrock credential chain. The request
uses Opus 5.5 at high effort through the typed naming client's bounded,
at-most-once HTTP transport. Its rate card reserves $4 per million input tokens
and $20 per million output tokens; confirm that rate card before enabling.

Run a single `derived-worker` with `POLIS_JOBS_DERIVED_WORKER=1`,
`POLIS_JOBS_ENV` and its existing dedicated queue connection settings. Stop
older map-only derived workers first: they share the derived queue. No web or
participation database login is used. The worker releases the source and
claim connections before the model call; heartbeats use short separate
connections. No key or switch is added to Compose by this change.

Admission and execution also require the numbers capture's separate
`POLIS_TOPIC_REPORT_READ_DATABASE_URL` (and, for TLS,
`POLIS_TOPIC_REPORT_READ_PASSWORD_FILE`), using the existing
`polis_topic_report_reader` role. Before admission and immediately before a
provider call, a bounded read checks every captured comment's current
visibility. Missing, inactive, muted, moderated-out, or unaccepted comments
under strict moderation refuse the job, as does an unavailable check. The read
connection is released before provider work. The saved numbers and prompt stay
unchanged; refusal never buys a replacement. A later report read suppresses
all generated prose for a capture containing any now-hidden comment, including
prose that did not cite that comment. Saved numbers remain available through
the existing comment filter. No comment lock is held across a model call, so
visibility is checked at the read boundary, not frozen during generation.

The cap is a lifetime ceiling across all report-text jobs and environments in
that database. Admission serializes on a report-only lock and reserves each
call's conservative maximum in its immutable job specification: one byte per
input token and 32,000 output tokens, including thinking. Narrative requests
allow 32,000 output tokens, other requests 16,000. Failed, cancelled and
uncertain jobs retain their reservations. Only the first queue attempt may
call the provider. A crash after a paid call can leave text unavailable, but a
retry cannot charge again. Retain those job records; deleting them would erase
budget history. Direct SQL admission is outside this cooperative application
boundary.

Requests use only selected evidence, treat comments as untrusted data, require
citations, preserve consensus on disagreement, and use all groups' labels.
Narratives cite comments with at least 25 votes. Rust checks citations, group
sides, provenance and wording constraints before publication. It cannot prove
that arbitrary prose faithfully paraphrases a comment; review real generated
words before enabling broad use. Thinking blocks and keys are never stored.
Stored text is shown only with matching numbers and remains subject to the
reader's current moderation filtering. No migration or schema change is needed.
