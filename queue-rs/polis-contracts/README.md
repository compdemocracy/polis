# Shared Rust contracts

This dependency contains no database, HTTP client, credentials or provider work.
The CLI consumes this crate by path; other Rust services can share it the same way. The queue adapter
re-exports `Completion<Value>`; the route and CLI share `Pca2ErrorCode` spellings.
The CLI error envelope remains `polis-cli/1` and remains distinct from legacy
server wire bytes. Moving these types changes no queue SQL or route response.

`upstream` recognizes the error codes the server's routes return, plus the
narrative exchange. Guidance is curated; internal exceptions, dynamic SDK
text and localized client strings retain an HTTP fallback. Only allowlisted
codes are echoed. No automatic request retry is introduced. HTTP 200 failures
and unconfirmed writes keep `outcome: unknown`; recovery advice is not evidence
that a write was rejected.

Narrative input/export schemas remain owned by the exchange server. This change
does not claim all Node routes or the job DAG have typed Rust equivalents.

## Reviewing a contract

The reviewable artifacts are the contracts below (their names, fields and
rules), the JSON Schema documents and the golden fixtures under
`tests/fixtures/`, not the Rust source. Each serialized contract is versioned
by name (`delphi-job-result/1`, `delphi-run/1`): a field change is a new
version, never an edit of `/1`.

Both Delphi contracts encode through `wire` (`wire::to_json`, the bytes a
route serves, and `wire::to_json_pretty`, the bytes a fixture holds). For
the same value it writes the bytes Node's `JSON.stringify` writes:

- numbers as JavaScript writes them: `1`, never `1.0`; `0.0000015`; `1e-7`;
  `1e+21`. They are read with correct rounding, as `JSON.parse` reads them.
- object keys in JavaScript's order: array-index keys (`"0"`, `"12"`) first,
  ascending, then every other key in insertion order. A record keyed by
  topic or section keeps the order it was built or read in.
- the same string escapes: `"`, `\` and control characters only.

## `delphi-job-result/1`

One Delphi job's outputs as one versioned envelope: the shape a future
`GET /api/v3/delphi/runs/:job_id` serves. No route serves it yet. It is a
port of the Node contract in `server/src/contracts/delphiJobResult.ts` with
no field change.

Five states, told apart by `status`, each with its own rules:

| `status` | `job_id` | `as_of` | `attempt` | `failure` | `outputs` |
|---|---|---|---|---|---|
| `ready` | the job | completed_at | `null` | `null` | the requested families |
| `pending` | the job | `null` or a time | `null` | `null` | `{}` |
| `running` | the job | started_at | the current attempt (≥ 1) | `null` | `{}` |
| `failed` | the job | started_at | the attempt that ended it | a closed code, never log text | `{}` |
| `empty` | `null` | `null` | `null` | `null` | `{}` |

Every envelope has, in this order: `contract_version`, `job_id`, `run_id`,
`conversation_id` (the zinvite, never the zid), `report_id`, `status`,
`as_of`, `inputs` (the math snapshot the run captured: `math_tick`,
`math_env`, `vote_count`, `comment_count`, the models and prompt versions),
`attempt`, `failure` (`code`, `stage`, `attempt`, `at`), `pinned`, `label`,
`outputs`, `omitted`. `omitted` lists every family `outputs` does not carry,
so a client never reads "not requested" or "not produced" as "empty"; the
Rust type computes it from `outputs` and cannot disagree with it.

The nine families, and the run-record families (`delphi-run/1`) each is
read from:

| Family | Read from |
|---|---|
| `topics_by_layer` | `Delphi_CommentClustersLLMTopicNames`, `Delphi_CommentHierarchicalClusterAssignments` |
| `assignments` | `Delphi_CommentHierarchicalClusterAssignments` |
| `keywords` | `Delphi_CommentClustersStructureKeywords` |
| `umap` | `Delphi_UMAPGraph`, `Delphi_CommentHierarchicalClusterAssignments` |
| `visualizations` | `visualizations` (the datamapplot pages) |
| `narratives` | `Delphi_NarrativeReports` |
| `collective_statements` | `Delphi_CollectiveStatement` |
| `topic_stats` | `topic_stats`, over the run's math snapshot |
| `consensus_inputs` | the run's math snapshot only |

None of the run record's additions (each family's state, producing run,
upstream runs and publication, the math snapshot identity) is in `/1`: the
served bytes stay the Node shape. Serving them, or a family `/1` does not
have, is a `/2`.

**The proof that Rust and Node agree.**

- `schema_json()` is `server/src/contracts/delphiJobResult.schema.json` and
  `client-report/src/contract/delphiJobResult.schema.json` byte for byte, and
  `schema_json_alpha()` is
  `client-participation-alpha/src/api/contract/delphiJobResult.schema.json`
  byte for byte (that copy is prettier's layout; `schema.rs` reproduces it).
- `tests/fixtures/delphi-job-result/` holds 19 envelopes recorded by Node from
  the Node contract's own test fixtures (`contractHelpers.ts`: the five
  states, the four distinct recorded states, each family served alone, and
  one envelope of number, escape and key-order edge cases). Each is Node's
  `JSON.stringify(envelope, null, 2)` with keys in the schema's property
  order. Rust decodes each one and encodes it back to the same bytes, pretty
  and compact. To record them again, with the server's dependencies
  installed: `node queue-rs/polis-contracts/tests/fixtures/delphi-job-result/record.cjs`.
- The 30 values the Node contract test rejects are refused by the Rust type
  and by the schema.

**Where the Rust type is narrower than the schema.** Each value below passes
the JSON Schema and is refused by Rust, because the schema states the rule
only in prose or because JavaScript could not write the value back with the
same bytes:

- `omitted` that does not list exactly the families `outputs` lacks;
- a topic's `seen` that is not `agree + disagree + pass`;
- a cluster below `-1` (`-1` is unassigned);
- a tid, layer id or group id key that is not a canonical decimal (`"01"`);
- an empty topic key;
- an additional key of an open object (narrative documents, pca2 entries)
  that is an array index such as `"7"`: JavaScript lists such a key before
  the typed fields, an order a fixed field list cannot write;
- a duplicate object key (`JSON.parse` keeps the last one), and a string
  with an unpaired surrogate (Rust strings cannot hold one).

## `delphi-run/1`

One Delphi job's run record: who ran it, on what, how it went, and what each
result family it touches looks like now. It is the record a future
`GET /api/v3/delphi/runs` lists, assembled from tables and functions the
executor login can already read. No route serves it yet.

Fields, in this order:

- **identity:** `job_id`, `run_id` (`null` only for a legacy import, never
  an invented id), `root_job_id`, `parent_job_id`, `graph_id`,
  `conversation_id`, `report_id`, `origin` (`queued`, `legacy_import`),
  `kind` (`delphi_jobs.kind`);
- **execution:** `stage` (`polis_queue_jobs.stage`), `state`, `attempt`
  (`attempt_id`, `number`, `lease_epoch`, `max_attempts`, `outcome`,
  `started_at`, `ended_at`, `process_exit_confirmed_at`), and on a graph
  root `nodes`: each other node's `job_id`, `run_id`, `stage`, `state` and
  `attempt`;
- **math snapshot:** `math_snapshot`, the math the run is computed against:
  the math engine's published `math_main` row for the conversation, captured
  when the run is admitted, named as the row names it (`math_env`,
  `math_tick`, `caching_tick`) plus `data_sha256`, the digest of the captured
  `data` blob. Delphi computes no math of its own; `null` until admission
  captures the snapshot. A tick of -1, `math_main`'s default for a row never
  ticked, is not a published generation and is refused;
- **inputs:** what the run read when it started (its manifest's `inputs`):
  `math_env`, `math_tick`, `math_caching_tick`, `comment_set_sha256`,
  `vote_hwm`, and `inputs_sha256`, the sha256 of
  `{"math_env":…,"math_tick":…,"math_caching_tick":…,"comment_set_sha256":…,"vote_hwm":…}`
  in that order. The digest is computed, never stored, so it cannot
  disagree with the values. When both are present, the math the run read
  must be the snapshot it was admitted against;
- **configuration:** `config_effective` (kept byte for byte),
  `code_version`, `models` (`embedding`, `cluster`, `cluster_seed`,
  `topic_names`, `narrative`, `statement`), `prompt_versions`;
- **outputs:** `manifest_sha256` and `families`, one entry per result family
  the run touches (below);
- **cost:** `llm_tokens_in`, `llm_tokens_out`, `provider_requests`
  (`request_id`, `provider`, `batch_id`, `state`);
- `pinned`, `label`, `created_at`, `completed_at`, and `failure` (a closed
  code, never log text).

The closed sets are the executor's own, and a test reads them from the
migrations: `state` is `polis_queue_jobs.state` (`queued`, `running`,
`retry_wait`, `parked`, `succeeded`, `dead`, `cancelled`); an attempt's
`outcome` is `polis_queue_attempts.outcome` (the same plus `expired`);
`stage` is `polis_queue_jobs.stage` without the test-only `noop`; `kind` is
`delphi_jobs.kind`; a provider request's `state` is
`delphi_provider_requests.state`.

**The families.** A run produces these (`RunFamily`), in this order:
`Delphi_CommentEmbeddings` (the run's embedding model, granite-embedding-311m-multilingual-r2 at 384
dimensions since it replaced all-MiniLM-L6-v2); the EVoC and UMAP output,
`Delphi_CommentHierarchicalClusterAssignments`, `Delphi_UMAPGraph`,
`Delphi_UMAPConversationConfig`; keywords and features,
`Delphi_CommentClustersStructureKeywords`, `Delphi_CommentClustersFeatures`;
topic names, `Delphi_CommentClustersLLMTopicNames`; `topic_stats`;
`Delphi_NarrativeReports`; `Delphi_CollectiveStatement`; `visualizations`;
the topic map document, `Delphi_TopicMapDocument` (Postgres only, catalog
row 000049; stored only when the run's daemon sets
`DELPHI_TOPIC_MAP_DOCUMENT=1`). Stored families keep their
`delphi_result_catalog` names; `topic_stats` and `visualizations` have no
catalog row yet.

The other catalog families are legacy (`LegacyFamily`): Delphi's own math
stage (`Delphi_PCAConversationConfig`, `Delphi_PCAResults`,
`Delphi_KMeansClusters`, `Delphi_RepresentativeComments`,
`Delphi_PCAParticipantProjections`, and `Delphi_CommentRouting`, whose
priorities Delphi's stage 4 wrote), both retired because the math comes
from the math engine's `math_main`; `Delphi_CommentExtremity`;
`Delphi_TopicAgendaSelections`; `report_narrative_store`. A record lists a
legacy family only as published, carried by the DynamoDB import; no new run
computes or produces one.

**Each family is published on its own.** A family entry has a state:

| `state` | Carries |
|---|---|
| `not_started` | nothing else: the run will produce it and has not begun |
| `running` | `producer`, `upstream` |
| `succeeded` | `producer`, `upstream`, `batch`, `publication`: published, and served now |
| `failed` | `producer`, `upstream`, `failure` (`reason`, a closed code; `at`) |
| `superseded` | `producer`, `upstream`, `batch`, `publication`: published, then replaced by a later publication of the same family |

`producer` is the run (`job_id`, `run_id`) that produced the family, which
can be an earlier run than the record's own. `upstream` names, for each
family this family depends on, the run it was computed from. `batch` is the
stored batch (`batch_id`, the attempt that sealed it; `content_sha256`;
`row_count`). `publication` is the family's own pointer generation and the
scope it belongs to. Today the database keeps one pointer per conversation
and scope, so the families of one run share a scope and generation; the
record already has one publication per family.

The dependencies between families, declared in `RunFamily::upstream`. When
an upstream family's publication changes, its dependents are recomputed; a
dependent whose `upstream` run is not the upstream family's current producer
was computed over an older run:

| Family | Depends on | Why |
|---|---|---|
| `Delphi_UMAPGraph`, `Delphi_UMAPConversationConfig`, `Delphi_CommentHierarchicalClusterAssignments` | `Delphi_CommentEmbeddings` | UMAP and EVoC run on the embeddings |
| `Delphi_CommentClustersStructureKeywords`, `Delphi_CommentClustersFeatures` | `Delphi_CommentHierarchicalClusterAssignments` | keywords and TF-IDF features are per cluster |
| `Delphi_CommentClustersLLMTopicNames` | `Delphi_CommentHierarchicalClusterAssignments`, `Delphi_UMAPGraph` | topics name the clusters, from the comments nearest each centroid in the UMAP map |
| `topic_stats` | `Delphi_CommentClustersLLMTopicNames`, `Delphi_CommentHierarchicalClusterAssignments` | the votes on each topic's comments, over the math snapshot |
| `Delphi_NarrativeReports` | `Delphi_CommentClustersLLMTopicNames` | narratives are written over the topics run that named the topics |
| `Delphi_CollectiveStatement` | `Delphi_CommentClustersLLMTopicNames` | a statement is written for a topic |
| `visualizations` | `Delphi_UMAPGraph` | the datamapplot draws the UMAP run's map |
| `Delphi_TopicMapDocument` | `Delphi_UMAPGraph`, `Delphi_CommentHierarchicalClusterAssignments`, `Delphi_CommentClustersLLMTopicNames` | the topic map is drawn from the run's positions, its clusters at every layer and its topic names |

Legacy families have no declared dependencies.

A `DelphiRun` is built only through `DelphiRun::new` or by decoding, and
both refuse:

- a legacy import with a run id, stage, attempt or nodes, or that is not
  terminal; a queued job without a run id or a stage;
- a `kind` that does not follow from the stage (`pd_enqueue`: `full_pipeline`,
  `narrative`, `math_rebuild`; a graph node: its stage without `graph_`);
- a graph position that does not hold: a job that is its own parent, a
  parent other than the graph's root, a parent outside a graph, a graph
  stage outside a graph or a writer stage inside one, nodes on a record
  that is not the root's, a node listed twice;
- a running job without a running attempt or a running attempt on any
  other job; a succeeded job whose attempt did not succeed; a running
  attempt that has ended; `completed_at` before the job is terminal;
- a `failure` on a job that is not dead or cancelled, a `cancelled` code on
  a dead job (or another code on a cancelled one), a failure naming an
  attempt other than the job's last;
- a clustering seed without a clustering model; a submitted or completed
  provider request without its batch id; a provider request or a family
  listed twice;
- a family state without exactly the parts its row above lists; an
  `upstream` that does not name each declared upstream family exactly once;
  a family produced here under another run id, in a batch other than the
  one its last attempt sealed, or published by a job that has not
  succeeded; another run's family listed as anything but published;
- a legacy family listed as anything but published, or produced by a job
  that is not a legacy import; a run whose inputs read other math than the
  snapshot it was admitted against;
- any unknown key, at any depth.

`tests/fixtures/delphi-run/` holds eleven golden records (writer runs that
succeeded, are running, died, and were cancelled queued and running; a
parked narrative batch with its provider request; a synchronous statement
save whose family was superseded; a graph root with its nodes and a graph
node; a legacy import; a math rebuild whose lease expired). Together they
use every job state, attempt outcome, stage and family state; each decodes
and encodes back to its own bytes.

`delphi_result_read` is the request/refusal contract for the assignments-only
`GET /api/v3/delphi/runs/:job_id?families=assignments` route. Success uses the
unchanged `delphi_job_result` types; the `delphi-run/1` companion supplies
per-family producer provenance. The two route switches remain off by default.

## `polis-topic-report/1`

The topic report of one conversation: one stored document per conversation
and Delphi run, of one moment. It holds the run's topics in the report's
order, the comments participants are shown, the votes on them by opinion
group, the numbers the votes give, and, where they are written, how the groups
differ and each topic's narrative report and collective statement. No route serves it and no job
stores it yet. The types are in `src/topic_report/mod.rs`, the numbers in
`src/topic_report/numbers.rs`.

**Votes are named counts** (`{"agree": 30, "disagree": 5, "pass": 13}`), never
signed numbers. Whoever reads stored votes decodes them with the storage
convention before they come here. A document holds no participant.

**One moment, and the math.** Everyone's votes, each group's votes, the
importance and the comments' moderation are read at one moment
(`read_at_ms`). Who is in which group, and which comments represent it, are the
math's: `math` names that result (its environment and its tick, or null when
they are not known).

**The comments it does not hold.** `conversation.comments` says how many
comments were `submitted`, how many of them were `moderated_out`, and how many
are `waiting`: no moderator has looked at them, and participants are shown none
until one does (0 where a comment is shown without that). With the comments in
the document these are never more than were submitted, and can be fewer: a
comment can be inactive or muted, or newer than the run.

**What the inputs cannot hide.** They are refused when the groups have more
votes than everyone, when there are more comments than were submitted, and, as
a check on the sign, when the votes say the opposite of the math about most
representative comments: the math read the votes by itself. One whose votes say
neither does not count. That needs two groups and a representative comment that
counts. Nothing in the counts shows everyone's votes read later than the
groups': the job that reads them has to test that it is one read.

**The numbers.**

| Number | What it is |
|---|---|
| `consensus` of a comment | Group-informed consensus: the mean over the groups of `(agree + 1) / (agree + disagree + 2)`, the number the report's topic pages show, bit for bit. 1 is all groups agree, 0 all groups disagree. |
| `consensus_either_way` | The larger of that and the same number for disagreeing. |
| `inclusion` | `agree` when `consensus` is 0.8 or more, `disagree` when the same number for disagreeing is (`consensus` 0.2 or less), both only with votes from at least 5% of every group; else `not_enough`, or `too_few_votes` when some group has too few. |
| `same_side` | Every group leans the same way: in every group more agree than disagree, or in every group more disagree than agree. False with fewer than two groups: one group is not all of them. Only where this is true may a page or a text say "all groups agree" of a comment, or "all groups disagree". With three groups or more a comment can have enough consensus while one group is even or leans the other way. |
| `distance` | How far apart the groups are on a comment: the highest group's share of agree less the lowest's. |
| `sides` | What each group did with a comment at a 90% interval: `agrees`, `disagrees` or `nobody_agreed` (it disagrees, and nobody in it agreed). A group that is on no side is `too_few_votes` (three agrees and disagrees or fewer: it would be on no side were they all the same), `split` (40% to 60% of its agrees and disagrees are agrees) or `neither` (a lean its votes cannot say clearly). It is the stricter fact, and the text on how the groups differ goes by it: a group can lean with all the others and be on no side. |
| `representative` of a group | The comments the math chose for it, and whether by agreeing or disagreeing. |
| `apart` | The 40 comments the groups are furthest apart on, of those that are `not_enough` and that the groups are not together on. They are together when all clearly agree, when all clearly disagree, and when all lean the same way (`same_side`) with none of them clearly on a side: a comment few people voted on and nobody opposed, say. The list is by distance and no distance is too small for it, so in a united conversation it can end with comments the groups hardly differ on, such as one where a group is clearly on a side and the others lean the same way. One with fewer than two groups has none. |
| `importance` | The share of votes that said important, plain. Null for everything when nobody in the conversation said it (fewer votes than the rule's `importance_least`, which is 1); `order` is then `consensus`. |
| a topic's `consensus`, `consensus_either_way` | The means over its comments. |
| a topic's `included` | Its comments with enough consensus, most important first, then by `consensus_either_way`, then by votes. A collective statement is written from the first ten. |
| a topic's `chosen` | Which texts the rule gives it: a narrative report for the top third of the topics, at least 3 and at most 10; a collective statement for those of them with 3 comments or more to include. A text it does not give is refused. |

Topics are ordered by importance, then by `consensus_either_way`, then by
votes. A topic that holds exactly the comments of a finer one is that topic's
other name (`also`), not a second topic. The thresholds are in the document
(`rule`), so an older document still says what its numbers mean.

Where this differs from the report's topic pages
(`client-report/src/util/consensusThreshold.js`): a comment all groups
disagree with can be included, and a voter is counted once in the share of a
group that voted (the pages add agrees and disagrees to a count that already
holds them).

With three groups or more, a comment that is exactly on 0.8 by hand can come
out one bit under it and not be included, depending on the order of the groups:
the number is kept as the pages have it.

**How the groups differ** is one text for the conversation: a few sentences for
each group, from each group's representative comments and those of `apart`.
Every clause names its comment and what it claims every group did with it, and
the document refuses a claim the votes do not bear out. A claim may say less
than the votes: `disagrees` where nobody agreed, `neither` where the group is
split. Never more: only a group whose side is `split` may be written as "split".
It may be absent, and needs two groups.

**The other texts.** A narrative or a statement is sentences of clauses, and every
clause cites at least one comment, each once: of its topic for a narrative, of
the comments the rule offers for a statement. Each text carries how it was
generated (`made`: the job, the model, the effort, the instructions' version
and digest, the digest of the whole request, the tokens, the times) and the
digest of the document it was written from (`numbers_sha256`, which texts do not
change).

**Putting the texts in.** `Report::with_texts` refuses them all when one does not
hold, for a job that must know that its text does. `Report::with_texts_that_hold`
leaves that one out, and says which and why, for whoever serves the document.
When the numbers are worked out again, the texts still name the document they
were written from: serve the newest complete numbers with only their matching
texts. Missing text does not delay newer numbers; keep older captures as dated
versions.

**What a reader gets.** Comments can be held back after the document was stored
(moderated out, say). `Report::for_reader` gives the same document without them:
each one's words and votes, its id in every list, and every sentence that cites
it. A narrative's paragraph goes whole when one of its sentences does: its title
cites nothing and can be about that comment, and the sentences after it can lean
on it. A statement and what is said of each group keep their other sentences. A
text with nothing left is null, and a narrative can have no `lead`. The numbers,
the topics and their order stay as they were stored, so a topic's totals still
count such a comment, and `held_back` says how many comments were taken out (0
in a stored document). It is the last step, after the texts are in: such a form
is not for `check`.

**Checking one.** `Report::check` works every number out again from the stored
document's own counts and rule and refuses a document that says otherwise.

**Compiling it in another crate** takes `serde`, `sha2` and `serde_json` with
`float_roundtrip`. Without that a digest comes out different; a test inside
`mod.rs` fails in a crate that does not have it.

**Fixtures**, under `tests/fixtures/topic-report/`:

- `biodiversity.report.json`: a public conversation, two groups, numbers only,
  and nobody could say important. `record.cjs` makes its inputs from the public
  data in this repository, and records the consensus the report's own
  JavaScript gives each comment, which the test compares to the last bit.
- `three-groups.report.json`: a small made-up conversation with three groups,
  importance, how the groups differ, one narrative and one statement. How its
  texts were generated is placeholders.
- `three-groups.reader.json`: the same as a reader gets it with comment 2 held
  back. Its narrative has no lead, and one of its two paragraphs.

To write a document from a case file:
`cargo run -p polis-contracts --example topic_report < case.json` (from
`polis-cli/`). Comment ids after `--` give the reader's form without them.

## Reading the clustering and the run a result belongs to (`delphi_provenance`)

No wire format is defined here. This module reads, as types, the identity a
client of Delphi results already holds:

- **A topic key** is `<label>#<layer>#<cluster>`. The first part is a
  **clustering label**: the text the run that clustered the comments wrote
  into every key of its topics. For a run on the Postgres result store it is
  that run's job id, which is not always the job a result was asked for: a
  later run that kept an earlier run's topics still carries the earlier label
  in every key. A label is not a promise of a job. A key imported from the
  earlier store carries the id that store gave the run, which has no run
  record; the pipeline run by hand writes `pipeline_run_<uuid>`. So a label
  is compared with other labels and never looked up as a run. One text in
  that place is no one clustering's label: `unknown_job`, which every run
  given no job id writes, so that two clusterings can carry it
  (`ClusteringLabel::names_one_clustering()` is false for it alone). `TopicKey::clustering_label()` gives it (the
  text before the first `#`, the rule `polis delphi show` applied by hand;
  other readers of topic keys apply other rules today and are not changed).
  `TopicKey::parts()` gives label, layer and cluster only when the key is
  exactly those three parts, each number in the one spelling the pipeline
  writes; a key in any other shape gets none.
- **A key written without a label** is `layer<L>_<C>`, the form the
  pipeline's models write when they are given no key.
  `TopicKey::unlabelled()` gives its layer and cluster. It names a topic and
  no clustering, and none is invented for it.
- **A narrative section's name** is, for a topic section, the topic key with
  each `#` written as `_`. `SectionKey::reading()` reads it from the right
  (the cluster, then the layer, then everything before them as the label),
  because the labels above hold underscores themselves. A global section
  (`groups`, `group_informed_consensus`, `uncertainty`, bare or behind
  `global_` or `<text>_global_`) names no topic. The form without a label is
  read as such, and any other name as nothing. The name is a lossy copy of
  the key (a provider batch rewrites other characters as `_` and cuts the
  request id it rebuilds the name from at 64 characters). For the labels the
  pipeline itself writes that changes no label: a job id is not altered, and
  is not cut while the conversation id, the layer and the cluster have 25
  digits or fewer together; a cut `pipeline_run_<uuid>` name reads as the
  same label or as nothing. For a label of another shape the stored name can read as another
  label, so what is read is the label of the name as stored.
- **A public job id** is a uuid or the frozen alias of a legacy import. Only a
  uuid can have a run record to ask for: `PublicJobId::run_record_id()`.
- **A run record** lists, for each family of the bundle a job published, one
  run, and the run each upstream family came from.

**A producer, or only a last writer.** For most families the one run a record
names produced every row: a full pipeline run replaces them whole.
Collective statements, narrative reports and the server's report-narrative
cache are rewritten whole by every write with every earlier row copied
forward, so the run a record names for one of them is its last writer and
the rows inside were written by many jobs, possibly over many clusterings.
`ResultFamily::rows()` says which kind a family is, and
`DelphiRun::written_by()` gives the record's run as `Producer` or
`LastWriter`, so that a last writer is never taken for the producer of a
row. `DelphiRun::inputs_from_other_runs()` compares whole families: for one
of these three it compares what the last writer read, and an empty answer is
not proof that every row belongs together.

**The clustering of a row.** For those three families it is read from the
row itself: a collective statement's `topic_key` (`TopicKey::clustering()`),
a narrative report's `section` (`SectionKey::clustering()`); the
report-narrative cache carries none and is left out. What is read is what
the row says: a collective statement's `topic_key` is the key the caller of
the save sent, stored as given. A `RowClustering` is a label, `NoLabel` (a
topic named without one, or under `unknown_job`), `NoTopic` (a global
section) or `Unread`. `PublishedLabels::of()` collects the labels the published topic
names carry, which may be one, none or several, and
`PublishedLabels::standing()` says where a row stands against them:

| The row | The published topic names carry | Standing |
|---|---|---|
| has a label | that label and no other | `PublishedClustering` |
| has a label | that label among several | `OneOfSeveralPublished` |
| has a label | other labels, or none | `AnotherClustering` |
| names a topic without a label, or under `unknown_job` | anything | `NoLabel` |
| is a global section | anything | `NoTopic` |
| is in no form read here | anything | `Unread` |

Which of several published clusterings a page draws is not decided here; a
row among several is never reported as over the published one.

`tests/delphi_provenance.rs` checks these against the golden results and
against recorded run records of real local sequences (a full pipeline run, a
collective-statement save over its topics, a second full pipeline run; and a
second save after the second run). For that last record the recorder also
kept the stored rows of the bundle the save published. The record names one
job for the collective statements and nothing in it names the first run; the
two rows' own topic keys carry one label each, the first run's and the
second's.

## Current participant identity wire entries

`auth_envelope`, `participant_token`, and `participation_init` describe the
current Node responses. Their `/1` versions are documentation identifiers, not
extra fields sent to clients. They introduce no handler, authentication, database,
or routing change. Deserializing these types does not verify a JWT, authorize a
request, or establish that a write succeeded.

`auth-envelope/1` describes `{token,token_type,expires_in}` in that order.
`ensure-participant.ts` emits `token_type:"Bearer"` and `expires_in:31536000`.
The **implementation** of `attachAuthToken()` in
`server/src/auth/attach-auth-token.ts` wraps `res.json`, checks for a token and a
non-null, non-array object body, and injects unless `body.auth` is JavaScript
truthy. It has no HTTP status filter: JSON error objects are eligible, including
`failJson` bodies, if execution reached this middleware and a token exists.
Earlier middleware errors do not acquire a token retroactively. Null, primitives
and arrays are unchanged; a truthy existing `auth`, including `{}` or `[]`, wins.
Falsy existing values (`null`, `false`, `0`, `""`) are replaced in place. A new
`auth` key is appended; integer keys still enumerate first. The source header's
success-only description does not match this default function. The separately
exported conditional/options helpers do filter status codes; they are not this
entry. The rule concerns `res.json` interception, not direct `send`/`end` calls.
The expiry is a numeric literal enforced by `auth_envelope::Expiration`; its
`EXPIRATION_SECONDS` constant also supplies `post_votes::Auth` and
`post_comments::Auth` validation.

In `server/app.ts`, this middleware is mounted only on POST
`/api/v3/comments`, `/api/v3/topicAgenda/selections`, and `/api/v3/votes`.
On comments and votes, parameter checks between `ensureParticipant` and
`attachAuthToken` can return 400 without `auth`, even after minting a token.
Other emitters write the same value directly: `routes/participation.ts` attaches
it to `participationInit`'s 200 body only (its `failJson` 500 gets none), while
`invites/treevites.ts` writes it in the acceptInvite and login responses.

`participant-token/1` describes `issueParticipantJWT` in
`server/src/auth/jwt-utils.ts`. `participant-token-header/1` describes its header:
`{alg:"RS256",typ:"JWT"}`, with no `kid`. The common payload order is `aud,iss,pid,uid,exp,iat,conversation_id,sub`,
then the kind-specific fields:

| Kind | Subject | Trailing fields |
| --- | --- | --- |
| Anonymous | `anon:<uid>` | `anonymous_participant:true` |
| XID | `xid:<identifier>` | `xid`, `xid_participant:true` |
| Standard user | `user:<identifier>` | `oidc_sub`, `standard_user_participant:true` |

Audience and issuer are configured strings. XID and OIDC identifiers must be
nonempty when minting. `exp` is one clock read in whole seconds plus 31536000;
`iat` is a separate clock read, so their difference is not asserted equal to
31536000. Claims have no added enum tag. These wire types enforce shape and true
kind flags; subject/identifier relationships and configuration are minting rules,
not validation performed by these deserializers. The local wire examples use
unsigned text. The recording test reads the existing
public test tokens in `server/__tests__/fixtures/participant-jwt/recordings.json`:
for each of the three `valid` kinds, both decoded Node header and payload must
re-encode byte for byte through these types. Those recordings are checked against
the live minter by the dedicated Jest test on every run of that suite. Re-signed
boundary variants describe verification behavior, not the minter's wire output,
and are excluded here. This test decodes wire data; it does not verify signatures.
The auth injection rule and row objects still lack that live Node characterization
link; their examples and schema-copy checks alone do not detect Node source drift.

`participation-init-participant/1`, `participation-init-x-info/1`, and
`participation-init-conversation/1` cover only `ptpt`, **`user.xInfo`**, and
`conversation`, respectively, inside `GET /api/v3/participationInit`. These do not
replace the schema for the whole response. `ptpt` starts as null; with no effective user it
stays null, but a user with no matching participant produces undefined and the
key is omitted by JSON serialization. `user.xInfo` is absent when no XID record
exists. `conversation` starts null in the early no-conversation response; the
normal path supplies the object. The nested row types describe present objects.

The order is **physical-column-order-dependent**. The baseline below comes from
`server/postgres/migrations/000000_initial.sql` and active migrations `000008`,
`000013`, `000015`, `000018`: this is the **bootstrap layout**. Archived migrations
are not applied on a fresh installation. The supported legacy layout documented
in `docs/migration-legacy-contract.md` has no `branding_type`, retains
`dataset_explanation`, `is_curated`, and `need_suzinvite`, and may place
`prioritize_seed` and `use_xid_whitelist` elsewhere because archived migrations
`db_000004.sql` and `db_000010.sql` appended them with ALTER. The bootstrap
`Conversation` type rejects that object (`missing field branding_type` or
`unknown field is_curated`). Pinning a legacy variant needs its own recording;
changing column order alone is insufficient. Participant and XInfo legacy column
order is also unverified. Do not replace an explicit projection with a sorted map.

* `ptpt`: `pid,uid,vote_count,last_interaction,subscribed,last_notified,nsli,mod,created`.
  `_getParticipant` in `server/src/routes/participation.ts` selects `p.*` and an
  activity-derived `vote_count`. The duplicate name overwrites its value without
  moving its original position; the route deletes `zid`.
* `user.xInfo`: `uid,xid,x_profile_image_url,x_name,x_email,modified,zid,pid`.
  `getXidRecord` in `server/src/xids.ts` selects `*`; `getUser` in
  `server/src/user.ts` deletes `owner,created`. Migration `000015` appends
  `zid,pid`. The nested `zid` remains, including null for legacy owner-bound rows.
* `conversation`: `topic,description,link_url,parent_url,upvotes,participant_count,is_anon,is_active,is_draft,is_public,is_data_open,profanity_filter,spam_filter,strict_moderation,prioritize_seed,vis_type,write_type,help_type,write_hint_type,style_btn,socialbtn_type,subscribe_type,branding_type,bgcolor,help_bgcolor,help_color,email_domain,use_xid_whitelist,owner,org_id,context,course_id,owner_sees_participation_stats,auth_needed_to_vote,auth_needed_to_write,auth_opt_fb,auth_opt_tw,auth_opt_allow_3rdparty,modified,created,importance_enabled,treevite_enabled,xid_required,topics_enabled,site_id,translations,hasMetadata?,ownername?,is_mod,is_owner,conversation_id`.
  `getOneConversation` in `server/src/server-helpers.ts` selects
  `conversations.*,u.*` (`uid,site_id`) and computed `modified`. The duplicate
  `modified` stays in its original position. The helper deletes `uid`, appends
  its decorations, and the route deletes `zid` and appends `conversation_id`.
  `translations` is `[]` here because this caller supplies `lang=null`.
  `hasMetadata` is present only as true. `ownername` may be a string or null;
  it is absent for context `hongkong2014` (or an undefined owner name).
  `auth_opt_allow_3rdparty:null` remains null: the helper defaults only undefined.

PostgreSQL BIGINT columns remain JSON strings, including values beyond JavaScript's
safe integer range; integer columns and the computed `vote_count` are numbers.
Nullable columns require a present null key. These entries follow the bootstrap
migration chain's nullability. `participation_init::Participant` follows its NOT
NULL columns (and omits `zid`); the older `participants_read::Participant` keeps
all fields optional to replay its existing participant-read recordings. That older
permissive type does not assert that those SQL columns are nullable.
Conversation examples use an integer owner and string site ID because the helper
must successfully resolve the owner; nullable SQL columns do not imply every
combination can be served.

Six JSON Schema copies live in the existing `queue-rs/schemas/` directory. The
integration test compares them byte for byte with the Rust schema builders and checks generated
wire examples, key order, omissions, nullability, kind flags and the auth rule.
Regenerate from the `polis-cli` workspace with:

```sh
POLIS_CONTRACTS_WRITE_SCHEMAS=1 cargo test --locked -p polis-contracts --test identity_contracts
```

## Public build version

`version::Response` is the six-field body of `GET /api/v3/version`, in Node's
field order: `version_base`, `version_display`, `commit`, `distance`, `channel`,
`source`. It is HTTP 200 JSON with `Cache-Control: no-store`; HEAD has the same
length without a body, and a matching ETag can produce Express's 304.

`src/fixtures/version.json` and `version-fallback.json` contain the exact Node
handler response bytes, with no trailing newline. `version-recording.json`
records the source pin, input values and hashes. The fallback was recorded with
no generated module. The image differential in
`../polis-api/conformance/version-images.py` exercises the handler loaded from a
server image and the real Rust HTTP listener, then compares their response bytes.
Use `--record <fixture-path>` to refresh a recording from matching image builds.
