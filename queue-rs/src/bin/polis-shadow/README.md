# Comparing Node's answers with the shadow's

`polis-shadow` reads the log lines written for every vote that nginx copies to
the read-only Rust shadow service (`votesShadow` in `RUST_API_ROUTES`), joins
them by nginx's request id, and prints aggregates and a verdict: how many votes
were copied and observed, how many the Rust writer would have admitted and why
it would have handed the rest back, whether its would-be status, stored vote,
next statement and counts agree with what Node actually did, the shadow's
latency, and the stop rule's inputs. It never prints a request id, a
conversation or statement number, a participant or any text, and it writes
nothing.

It does the same for copied comments (`commentsShadow`), with a comparison of
its own: see "The comment route" below. The two routes are entries in one
table:

| `--route` | Copies of | The shadow's name | Node's side |
|---|---|---|---|
| `votes` (the default) | `POST /api/v3/votes` | `votesShadow` | its handler's `vote_reply` line and its access line |
| `comments` | `POST /api/v3/comments` | `commentsShadow` | its access line only |

Every query of a route names that route's own shadow, its own nginx route and
its own path on Node's access line. nginx puts its request id on every route
it copies, so a query that read Node's access lines by method alone would
count one route's requests in another's report; a test holds that neither
report changes by a byte when the other route's lines, and a third route's,
are in the same log.

It is a binary in the queue adapter package, like `polis-version`, and uses that
package's toolchain and dependencies. It has no AWS SDK: it runs the AWS CLI as
a subprocess, with the caller's credentials, region and proxy.

```sh
cd queue-rs
cargo build --locked --release --bin polis-shadow
cargo test --locked --bin polis-shadow
```

For a Linux aarch64 machine, build it there or in a native `rust` container on
an arm64 host (the package needs `pkg-config` and `libssl-dev`).

## The lines it joins

| Line | Written by | What the tool reads |
|---|---|---|
| `shadow_edge` | nginx, each shadowed vote (`file-server/nginx/rust-api/shadow-http.conf.template`) | `request_id`, `edge_status` (Node's status as nginx saw it), `edge_upstream_s` (Node's time) |
| `shadow_mirror` | nginx, each copy | `mirror_status`, `mirror_upstream_status` (empty: not copied), `mirror_s` (how long the copy held the participant's connection) |
| `vote_reply` | Node's vote handler (`server/src/routes/votes.ts`), only for a request carrying nginx's `X-Request-Id` | `node_status`, `node_next` (`statement`, `topical` or `none`), `node_remaining`, `node_total`, `zid`. The line names no statement. Lines written before that was so name the one Node served (`node_next_tid`); the tool never reads it |
| `http_request` | Node's access line, which carries `request_id` for such a request (`server/src/server-middleware.ts`). Its `message` is written `"http_request http_request"` (winston appends the meta's `message`); the queries accept both spellings, and a test refuses a query that tests the single one. It is read only where `http.route` is the route's own path, so a request Node refused before its router matched a route (its line names none) is not read | `http.status_code`: Node's answer when the route's middleware refused the vote before the handler; for every vote (with or without a request id), `http.route`, `http.status_code` and `duration_ms` for the stop rule's vote inputs |
| `shadow_observation` | the shadow service (`queue-rs/polis-api/src/shadow.rs`) | `outcome`, `admitted`, `status`, `reason`, the durations, `follow_on`, `remaining`, `total`, `prev`, `node_vote` |

None of the five carries a vote value. The shadow's line names no statement,
neither the one voted on nor the one it would serve next: a statement number
beside a conversation number and a time picks out one row of that
conversation's public votes, and with it a participant. The shadow uses the
numbers in process and prints classes (`node_vote`, `prev`, `follow_on`).
Every container on a web box writes into one log stream; each line above says
whose it is (`listener: "shadow"`, or Node's `service: "server"`).

## The queries, and what may leave AWS

The tool runs only the Logs Insights queries compiled into its route table
(`route.rs`); no command accepts query text. `polis-shadow queries` prints them.
Each is a filter, optional computed fields and one or two `stats` stages:

- the one-stage queries count lines by class (outcome, reason, status, the
  readback and membership classes) or take percentiles of durations;
- the join's first stage groups each request id's lines into one row inside
  Logs Insights and never leaves AWS; its second stage counts requests in each
  class, grouped only by Node's status and the shadow's would-be status.

Node is compared with the shadow only inside the join, request by request.
No two counts taken by different queries, or over different spans, are ever
set beside each other as Node's and the shadow's. (The stop rule compares a
metric with itself a week earlier; that is its definition.)

A test fails if any query's final stage groups by anything outside an allowlist
of class and status fields (`query.rs`, `GROUP_ALLOWLIST`), takes a maximum or
percentile of anything but a duration, counts on a request id, participant,
statement number, vote, address or text, or if a first stage groups by anything
but the request id. A second test fails if any query could return a statement
number in any form, and a third if a compiled query reads one at all. Only the
window's two bounds are filled in at run time, as integers.

**What leaves AWS: the aggregate rows of those queries (counts, shares,
percentiles) and the CloudWatch datapoints below; nothing else.** No row holds
a conversation or statement number. Nothing is written to disk.

What is printed is narrower still: counts, shares, durations, HTTP statuses
and words. A status is printed only when it is a number from 100 to 599. A
reason in the vote report is printed only when it is lower-case letters and
underscores; a class or reason in the comment report only when it is one of
the words compiled into the tool; anything else found in such a field is
counted and not printed. A test plants request ids, an address, a user
agent, a conversation's code, conversation, comment and participant numbers
and a text in the log, and in fields where a word or a status belongs, and
finds none of them in either report, in what a run prints as it goes, or in
a refusal.

The stop rule's metrics, read with `cloudwatch get-metric-statistics`: the
database's `CPUUtilization` (5-minute averages), and the load balancer's
`TargetResponseTime` p99 by hour and `HTTPCode_Target_5XX_Count` by day, each
also for the same window a week earlier. The vote inputs come from one more
query, `node_votes` (Node's access lines for every vote, by hour), run over
the window and over the same window a week earlier.

## Running it

From a machine whose AWS CLI is configured with a read-only identity that may
run Logs Insights on the server log group (`logs:StartQuery`,
`logs:GetQueryResults`) and read CloudWatch metrics
(`cloudwatch:GetMetricStatistics`):

```sh
polis-shadow run --route votes \
  --from 2026-11-10T00:00:00Z --to 2026-11-17T00:00:00Z \
  --log-group <server log group> \
  --db-instance <database instance identifier> \
  --load-balancer <app/name/id of the web load balancer>
```

`--last-days N` takes the place of `--from` and `--to`: the window is the N
whole UTC days that end at the latest midnight (00:00Z) that has settled
(below), so a timer runs `run --route votes --last-days 7` and needs no
date arithmetic of its own. Run at 00:20Z it reads the N days up to that
day's midnight; run before 00:05:10Z, the N days up to the midnight before.
N is at most 8 for votes and 92 for comments.

For a timer, two more options. `--report-dir <dir>` writes the report to
`<dir>/<window end date>-<route>.txt` (the directory is made if it is
missing, and the file is written beside itself and renamed, so a reader never
sees half of it) instead of standard output; a run of `--last-days 7` at
00:20Z on 2 December writes `2026-12-02-votes.txt`. `--summary-log <file>`
appends one line for the run:

```text
2026-12-02T00:21:07Z votes OK exit=0 window=2026-11-25T00:00:00Z..2026-12-02T00:00:00Z | status agreement: pass, 99.98 % (6002 / 6003); ... | node_vote: pass, ... | admitted share: reported, 99.93 % (6003 of 6007)
```

that is, when the run ended, the route, a verdict word (`OK` for pass,
`EXAMINE`, `TOO-LITTLE`, `STOP`, or `ERROR` when the run failed), the
exit status and the window, then the criteria read first, each with its mark
and value as the report prints them: status agreement, node_vote and the
admitted share for votes; the admitted share, would serve, the stored comment
and the author's vote for comments; and any other criterion that reads STOP
or MISS. A run that fails writes its error to the report's file and to
standard error, and its summary line carries no error text. Without either
option `run` prints the report and fails as before.

The window is at most eight days for votes. The join reads 60 seconds past
each bound (a request's lines are written up to the shadow's readback retry
apart) and counts only votes whose nginx line falls inside the window. One
week of the server log group is a few gigabytes per query scanned; the run
prints the total.

### A window is read only once it has settled

`run` refuses a window that ended less than **310 seconds** ago, before it
asks anything of AWS, and names the latest `--to` it can read. The number is
two delays added together:

- **10 s**: the shadow prints its line after it has read back what Node
  stored, two seconds after the copy arrived and once more at ten seconds
  when the first look found nothing. Its line is that much later than the
  request it describes, and than Node's line for the same request.
- **300 s**: the log's delivery. Measured once on this log group, each line
  could be queried within about five seconds of being written, and yet a
  query made while its window was still open returned nothing from the
  window's last two minutes. Five minutes is two and a half times that.

A comparison made over a window whose lines are still arriving sets requests
whose Node line has arrived beside observations that have not, and finds
differences that are not there. So a request is always paired by its request
id, never by time, and a window is never judged while it can still change.
`report` prints from saved results and cannot check when they were taken.

### No join is reported from part of its window

Logs Insights returns at most 10,000 rows. Every query's final rows are
groups of classes, a few dozen at most, but a join's first stage has one row
for every request id in its time range, and a busy day of votes has more
than 10,000. So a join is never given that many:

- one more query, `edge_bins`, counts nginx's lines in each five minutes,
  by the same test of a line's time as the join uses (from the window's
  start, up to and not at its end), thirty days of the window at a time so
  that its own rows stay under 10,000;
- the window is cut at five-minute marks into slices that each hold at most
  4,000 requests (a join also reads 60 s on each side of its slice, and ids
  with no nginx line; 4,000 leaves room for 50 requests a second there);
- the join runs once for each slice, a request belongs to the slice its
  nginx line falls in, and the slices' rows, which are counts, are added up;
- each slice's own total of nginx lines must equal `edge_bins` for the same
  span.

When a result may be cut off, the report says so and reports nothing from
it: a result of 10,000 rows, a slice whose total does not match (cut off, or
lines arrived between the two queries), or five minutes that alone hold more
than 4,000 requests. Those criteria read "not evaluated" and the verdict is
then never PASS. A test joins a day of 12,500 votes this way and gets, byte
for byte, the report of the day joined in one piece, also where the stand-in
for Logs Insights keeps only 10,000 rows of a first stage.

`polis-shadow report --route votes --results <dir>` prints the same report
from results saved as `<query>.json` (`get-query-results` output) and
`metric-<name>.json` (`get-metric-statistics` output). A join saved in slices
is `join.0.json`, `join.1.json` and so on.

Exit status: 0 pass, 1 stop (remove the shadow), 2 too little evidence (or a
criterion not evaluated), 3 an error, 4 examine (enough evidence, no stop, a
criterion missed: examine before the flip).

## What each number means

1. **Lines in the window**, by kind.
2. **The copy.** Copies logged; copied (the shadow's upstream status is set) or
   not (an empty upstream status: outside the 1 to 9999-byte body bound, or the
   shadow's host absent); the shadow's 204, 502 or 504; the copy's hold on the
   participant's connection (largest hourly p99, largest).
3. **Node's answers to shadowed votes, as nginx saw them**, by status, and
   Node's time.
4. **The shadow's observations.** Outcomes (`would_serve`, `would_hand_back`,
   `would_fail`, `shed`, `not_observed`, and, printed when there are any,
   `stopped`: a copy the shadow was still observing when it was stopped, past
   its bound, by where it was); the admitted share; hand-back reasons
   by count; would-be statuses; would-be failures (a CORS refusal is the
   prelude's 500 and is reported on its own, never counted as a would-be
   failure); Node's stored vote read back by the shadow (`same`, `ambiguous`: a
   quick change of vote, `different`: a vote-sign stop, `absent`,
   `unavailable`); the would-be next statement (`complete`, `absent`,
   `degraded`); membership (`hit`, `miss`, `new`, `revote`, `none`).
5. **Joined with Node.** Coverage (copied votes with an observation, where a
   copy nginx answered itself because the shadow's host was absent counts as
   copied, so a down shadow counts against coverage, and a `stopped` line is
   not an observation: such a copy counts against coverage and is printed on
   its own); Node replies from the
   handler and refusals before it; status agreement on admitted copies the
   shadow would serve, on Node's handler status where it replied (nginx's
   where it refused before the handler), with a Node 500 after the vote was
   stored as its own class, and two classes not compared: the participant went
   away (nginx 499) and a 5xx nginx answered with no reply from Node's
   handler; next statement presence and exhaustion where both
   answered 200; `remaining` and `total` equality. A self-check compares the
   second stage's total of nginx lines with the one-stage count: if they differ,
   the account did not run the two stages as written and the joined comparison
   is withheld rather than printed wrong. A query the account refuses is
   reported as refused.
6. **The shadow's latency** on admitted copies: queue, admission, selection,
   total and readback, append excluded.
7. **The stop rule** (any one is a stop), read over the span it names, and
   rules 3 to 5 against the same span a week earlier, which it also names:
   1. database CPU above 60 % in two consecutive 5-minute periods;
   2. the copy's hold above 10 ms p99 in an hour of at least 100 copies; or
      above 10 ms p99 in the hours of fewer than 100 copies taken together,
      once they hold 100 copies between them; or any copy above 60 ms in any
      hour. A p99 says how long the slowest one copy in a hundred was held.
      In an hour of fewer than 100 copies that is less than one copy, and the
      hour's p99 is its slowest copy (of 99, the 99th; of 100, the 99th of
      100 is the second slowest), so one slow copy in a quiet hour would stop
      the week: the week of 2026-11-12 said STOP for one 20 ms copy in an
      hour of 41, with every one of its 31,413 compared votes in agreement.
      Such an hour is printed, as too few to judge alone, with its slowest
      p99, its copies and its hour; its slowest copy is still held to the
      60 ms bound. The quiet hours are judged together instead: the p99 of a
      set of copies is above 10 ms exactly when more than 1 % of them were
      held above 10 ms (by nearest rank, floor(n / 100) of n copies lie above
      the p99), so more than 1 % of the quiet hours' copies above 10 ms is a
      stop, from the same 100 copies an hour's p99 is judged from. A shadow
      that adds 30 ms to every copy in hours of 50 stops. That week's 63
      quiet hours held 3,215 copies, and in all of them but the hour of 41
      the largest copy was within 10 ms: they would stop only if 33 of that
      hour's 41 copies had been held above 10 ms. Beside the stop rule's
      verdict the report counts the copies held above 10 ms in the window,
      every hour's included;
   3. the load balancer's p99 (all routes) more than 20 % **and** more than
      100 ms above the same hour a week earlier, in three hours in a row;
   4. vote errors: at least 10 of Node's 5xx on `POST /api/v3/votes` in the
      window, a share more than three times the same span's a week earlier
      **and** more than half a percentage point above it;
   5. vote latency: Node's `duration_ms` p99 for votes in an hour more than
      20 % **and** more than 50 ms above either of two figures of the week
      before, in three hours in a row: the median p99 of the week before's
      hours with as many votes, and the same hour a week earlier where its
      votes were alike. "As many" is a band: 20 to 99 votes an hour, 100 to
      299, 300 to 999, 1,000 or more; an hour of fewer than 20 is not
      judged. Node's vote p99 falls as an hour gets busier, and at the same
      volume it was the same in the weeks of 2026-11-05 and 2026-11-12
      (medians of 216 and 206 ms under 100 votes an hour, 209 and 203 from
      100, 186 and 194 from 300, 142 and 153 from 1,000). Set beside the
      same hour a week earlier whatever its volume, quiet hours after a
      surge read as a slowdown with nothing slower: that week said STOP on
      it. The bands keep an ordinary week's hours in each, and the median of
      a band's hours is the week before's typical hour at that volume. A
      band is judged only when the week before has at least three hours in
      it: the median of one hour is that hour, and of two their mean, so one
      slow hour would set it (three busy hours at 500 ms, where 142 ms is
      usual, read as within it against one hour of 600 ms); the median of
      three is the middle one, which no single slow or fast hour sets. A
      band with fewer has **no comparable baseline**: it is printed as such,
      which is neither a pass nor a stop, so the rule reads "not evaluated"
      for that band and the verdict cannot be PASS. The band alone would
      hide a rise of up to about 50 ms in an hour usually faster than its
      band's median, so each hour is also set beside the same hour a week
      earlier, when neither hour had more than twice the other's votes:
      between the bands' typical volumes the p99 fell by at most 23 ms each
      time the votes doubled, so within a factor of 2 volume alone moves it
      by under half the 50 ms floor, while the surge hours of that false
      stop had ten times the quiet hours' votes. On the week of 2026-11-12
      the two together breach 14 of 156 hours, in no run longer than 2.
      Votes slower at the same volume stop.

   Target 5xx over all routes are printed as context and are not a stop:
   they are non-zero on nearly every day and swing from 15 to 1,999 a day
   (deploys among them), so a day above the week before says nothing about
   the shadow. The floors and the three-hour runs exist for the same reason:
   one slow hour or one bad day happens every week; what the shadow could
   cause (database contention, a held connection) persists while it runs.

   A metric is read only when it has datapoints for at least 95 % of the
   window (database CPU: its five-minute averages; the load balancer: hours
   with a p99 in both weeks). Both exist for every period of a deployment
   that is up and has traffic: the database reports its CPU whether or not
   anything happens, and the load balancer has a p99 for every hour in which
   it answered one request. A load balancer with empty hours in more than
   one hour in twenty would read "not evaluated" here; the count of target
   5xx, which has no datapoint for a day without one, is for that reason
   not held to this. CloudWatch answers a wrong instance or load
   balancer name, and a span older than it keeps a period for, with no
   datapoints and no error; with fewer, rules 1 and 3 read "not evaluated"
   and the verdict is too little evidence, never "never fired". A breach in
   whatever was read still stops. Rules 4 and 5 are likewise not evaluated
   when no access line of Node's for the route was found in the window, or
   in the week before it.
8. **The criteria and the verdict.**

## The criterion for the week

| Criterion | Pass |
|---|---|
| The copy's cost | p99 at most 5 ms in each hour of at least 100 copies, and in the hours of fewer taken together (at most 1 % of their copies above 5 ms, once they hold 100 copies between them); largest at most 60 ms |
| Coverage | observations for at least 99.5 % of copied votes, a down shadow's included |
| Evidence volume | at least 5,000 admitted observations across at least 50 conversations, else too little evidence |
| Admitted share, copied share | reported, no threshold |
| Would-be failures | none (CORS refusals excepted and reported); a failure is a stop |
| Status agreement | 100 % on admitted would-serve copies, a Node 500 after store its own class; a disagreement is a stop |
| `node_vote` | `different` zero (a stop); `same` or `ambiguous` at least 99.9 % of admitted would-be 200s (a readback that never ran counts against it); no would-be 403 that Node stored |
| `remaining` and `total` | equal on at least 99.5 % where both served a statement |
| Exhaustion and presence | agreement at least 99.9 % |
| Membership | `hit` at least 98 % of `hit` and `miss` |
| Writer latency | admission p99 at most 100 ms, total p99 at most 400 ms |
| Follow-on and admission | `degraded` at most 1 % of admitted would-be 200s; no `admission_timeout` |
| The stop rule | never fired |

The copy's cost judges the hours as stop rule 2 does, at its own bound of
5 ms: an hour of fewer than 100 copies is not judged by its own p99, which
is its slowest copy, and the hours of fewer are judged together, by the
share of their copies held above 5 ms. Read every hour singly, the week to
2026-12-01 missed it on one hour of 18 copies whose slowest copy was held
21 ms, while no hour of 100 copies or more was above 5.0 ms; the comments
missed it at 6.0 ms, the slowest copy of an hour of a few. Results saved
before the hourly rows counted the copies above 5 ms (`over_cost`) leave the
criterion not evaluated when the hours of fewer hold 100 copies.

The verdict is STOP if any criterion is a stop, then TOO LITTLE EVIDENCE if
any is short or not evaluated, then EXAMINE if any other criterion missed,
else PASS. Every miss is examined before the flip.

## What it cannot compare

- **The drawn statement, and how the draws are weighted.** The shadow's line
  names no statement, so neither the two picks nor their distributions are
  compared (Node and the shadow draw independently at random, so an equal pick
  would be luck in any case). What is compared: whether each served a
  statement, the two counts, and membership. A difference in how the two
  weight their draws (the comment priorities of the math result) is therefore
  not detected here; the weighted draw itself is held, on fixed draws, by the
  vote writer's own tests.
- **Membership** detects only a candidate set that is too small, and about
  half of next votes land on the other web box (`prev: none`).
- **Ticks.** Both sides pick for the same request, so they are usually on the
  same math generation; a generation change between Node's pick and the
  shadow's is not excluded, because the shadow's line carries no tick age.
- **Topical picks.** Node's topic-agenda picks (`node_next: "topical"`) are
  excluded from every next-statement comparison.
- **The append.** Observe mode does not append, so its latency and degraded
  share are optimistic; its reads run beside Node's own pick, so its database
  load is pessimistic.
- **Not covered at all:** append contention, 202 unknown, 406 duplicates, the
  star write, notification state, the no-more-comments row, the live write
  location's hand-back replay, mixed routing and retries, drain on stop, and
  what clients do with the writer's answers.
- **Not copied:** requests that miss the exact location (a case variant, a
  trailing slash) and bodies outside 1 to 9999 bytes; a copy carries no query
  string.

## The comment route

```sh
polis-shadow run --route comments \
  --from 2026-11-10T00:00:00Z --to 2026-12-01T00:00:00Z \
  --log-group <server log group> \
  --db-instance <database instance identifier> \
  --load-balancer <app/name/id of the web load balancer>
polis-shadow queries --route comments
polis-shadow report --route comments --results <dir>
```

A comments window may be up to 92 days. That is a bound on what a run reads,
not a definition of enough evidence: enough evidence is the minimum counts
below, whatever span it takes to reach them. The stop rule is read over the
same window, and CloudWatch keeps five-minute datapoints for 63 days: a
window that reaches further back than that cannot have its database CPU
rule read, and its verdict is then too little evidence.

### Its lines

| Line | Written by | What the tool reads |
|---|---|---|
| `shadow_edge` | nginx, each shadowed comment | `request_id`, `edge_status`, `edge_upstream_s` |
| `shadow_mirror` | nginx, each copy | `mirror_status`, `mirror_upstream_status`, `mirror_s` |
| `http_request` | Node's access line for `POST /api/v3/comments` with a request id | `http.status_code`: Node's answer. Node writes no line of its own for a comment, so this is all of Node's side |
| `shadow_observation` | the shadow (`docs/post-comments-rust-handler.md`, "Observe mode") | `outcome`, `admitted`, `status`, `reason`, `strict`, `after_insert`, `vote_present`, `seed_present`, `body_class`, the durations, the classes of what it read in the database: `text_row`, `node_comment`, `node_txt`, `node_txt_difference`, `node_author`, `node_row`, `node_lang`, `node_vote`; and `zid`, only to count how many conversations the admitted copies are in |

The shadow's line carries no comment, participant or user number and no
text; the request id is the only thing that joins it to Node's line. An
admitted copy's line names its conversation by number (`zid`), as a vote's
does. The tool counts how many admitted lines carry one and how many
distinct ones there are; no query filters on, groups by or returns a
conversation's number. The tool reads none of the line's four text lengths,
and its allowlist refuses any query that would. A test reads the line's 34
keys and every closed set of words from the observer's own tests and fails
when the tool's lists, or the fixture lines its tests are built from, differ
from them.

### What its report says

1. **Lines in the window**, by kind.
2. **The copy**, as for votes.
3. **Node's answers to shadowed comments, as nginx saw them.**
4. **The shadow's observations.** Outcomes: `would_serve` (Node stores the
   comment: the handler would store it, or, in a conversation with strict
   moderation, `after_insert: moderator_email`, hand it to Node, which stores
   the same row and emails the moderators), `would_answer` (it would answer 409, 403, 401 or 400
   itself), `would_hand_back` (to Node, by reason), `would_fail`, `unknown`
   (no database-time anchor), `shed`, `not_observed`, `stopped` (the shadow
   was stopped while it observed the copy: counted apart, in no class, never
   judged, never covered). The admitted share, how
   many admitted copies are in conversations with strict moderation, how many
   conversations the admitted copies span (and how many admitted lines name
   none, in a window that reaches back before the line carried the number),
   what follows the insert on the would-be 200s (the notification task, the
   moderators' email, or not said, on a line printed before the shadow said
   it), how many strict-moderation hand-backs an older shadow printed, and
   what the copies carry (a vote, a seed flag, a size class).
5. **What the shadow read in the database** for admitted copies: the row
   that already had the text at admission, and Node's stored comment read
   back two and ten seconds later, as classes.
6. **Paired with Node by request id.** A request is paired when it has one
   nginx line inside the window, one Node access line and one observation.
   Printed with it: observations with no Node line, and Node lines with no
   observation. Only paired requests are judged. The would-be 200s are
   judged in two sets, counted apart: the ones outside strict moderation
   (criterion "would serve": what the live handler would store) and the ones
   in conversations with strict moderation (criterion "would serve, strict":
   the live handler hands them back, so their count is no condition of the
   verdict, and a disagreement among them is a stop all the same).
7. **The shadow's latency** on admitted copies.
8. **The stop rule**, as for votes, with Node's 5xx and p99 on
   `POST /api/v3/comments` in rules 4 and 5, and two differences. Rule 5
   compares Node's p99 by day, not by hour, and with the same day a week
   earlier, not within bands of volume: it needs 20 requests in the span in
   both weeks, comments come at about eight an hour, and a week has too few
   days for bands. Rule 2 applies as for votes; at about eight copies an
   hour no comment hour holds the 100 copies an hour's p99 is judged from,
   so the comment copies are judged together: more than 1 % of them above
   10 ms, once there are 100, is a stop, as is any copy above 60 ms. A
   comment shadow that holds every comment 50 ms stops. And the rule is
   read over the last eight days of the window at most, however long the
   window is: it is about what the copy is doing to production now, not
   about the evidence, and over months it would report any three slow hours
   there ever were (five-minute database CPU is not kept that long either).
   The copy's hold, rule 2, is read over the whole window. So a report
   over a long window does not say whether rules 1, 3, 4 and 5 fired before
   its last eight days, and it prints that. Rules 3, 4 and 5 compare a span
   with the same span a week earlier: once the copy has run for more than a
   week both spans are copied ones, and a slowdown that began with the copy
   no longer shows. The stop rule is therefore read while the copy runs, in
   a report whose window ends within the first eight days after
   `commentsShadow` is switched on (its verdict will be too little evidence;
   its stop rule section is what is read), and again each week; the report
   that reaches the minimum counts is not where it is first read. For either
   route, when not one span holds 20 requests in both weeks, rule 5 has
   compared nothing and reads "not evaluated", never a pass.
9. **The criteria, the minimum counts and the verdict.**

### Agreement, disagreement, not known

Node's status is the one on its access line. `N` is Node's status.

| The shadow's line | Node | Class |
|---|---|---|
| `would_serve`; `node_comment: own`, `node_txt: same`, `node_author: same`, `node_row: as_expected`, `node_lang: unset`, `node_vote: same` or `not_sent` | 200 | **agreement** |
| `would_answer` with status 409, 403, 401 or 400 | the same status | **agreement** |
| `would_serve` | 403, 400 or any other status below 500 that is not 200 or 409 | **disagreement**: a would-be status Node contradicts |
| `would_serve`; neither `text_row` nor `node_comment` is `own` | 409 | **disagreement**: Node found a duplicate the shadow did not |
| `would_answer` 409, `queue_ms` at most 2,000 | 200 | **disagreement**: the shadow calls a duplicate what Node stored |
| `would_answer` | any other status below 500 that differs | **disagreement** |
| `would_serve` or strict moderation; `node_comment: absent` | 200 | **disagreement**: no row has the text the handler parsed, ten seconds after Node said it stored the comment. This is the only form a text Node stored differently can take here |
| the same; `node_comment: other` | 200 | **disagreement**: the row with the text is not this request's |
| the same; `node_txt: different`, `node_author: different`, `node_row` naming a column, `node_lang: set`, `node_vote: different`, or `node_vote: absent` | 200 | **disagreement**: stored otherwise than the handler would store it |
| `node_vote: different` or `node_txt: different` on any line at all, paired or not | | **disagreement** |
| `would_answer` 409, `text_row: other`, `queue_ms` above 2,000 | 200 | **not known**: an observation that starts late finds Node's own row older than the five seconds within which it is taken for this request's, and calls it someone else's. That can happen only when the observation starts more than five seconds after Node stored the row, so 2,000 ms errs toward not known: a would-be duplicate on a copy observed between two and five seconds late is filed here although it is a disagreement |
| `text_row: own`, or `would_serve` with `node_comment: own` | 409 | **not known**: the same text sent twice by one person within five seconds. The shadow reads the first request's row as this request's own: at admission, or, when the second copy's admission ran before Node had stored the first (a double submit), at the read-back |
| `node_comment` `unknown`, `unavailable` or `not_checked`; `node_row` `moderated` (a moderator approved or rejected the comment between Node's insert and the read-back); `node_vote` `ambiguous`, `unavailable` or `not_checked`; outcome `unknown` (no anchor); a Node line with no status | any | **not known** |
| any | 5xx | **Node's failure**, its own class, with how many of those comments were stored all the same and how many without their author's vote |
| `would_hand_back` | any | not judged: Node's answer is the answer. A strict-moderation hand-back, on a line printed before strict comments were observed as writes, still has its stored comment judged |
| an observation with no Node line, or a Node line with no observation | | counted, never judged. Where the handler would store the comment or answer it itself, the request has no Node line, and nginx saw Node answer another status (the participant staying, and no 5xx), the count is printed and the verdict is EXAMINE: Node's own status is not in hand, and the two cannot both be right |

What is not known is never an agreement and never a disagreement, however
many there are, and never counts toward a minimum. A pass over the judged
part says nothing of an unjudged part, though, and a read-back that fails or
never runs does not fall evenly on all comments: when more than 5 % of the
comments the handler would store, or of the stored comments read back, are
not known, the verdict is EXAMINE.

### What stops it

The verdict is STOP on any one of:

- any disagreement in the table above (each is definite, and stays a stop
  until it is explained);
- `would_fail`, or a would-be 5xx other than a hand-back's 502;
- the stop rule (database CPU, the copy's hold, the load balancer's p99,
  Node's errors and p99 on comments).

A stored language (`node_lang: set`) is among the disagreements on purpose.
The handler stores no language, and Node stores one only when its
translation service is switched on (`SHOULD_USE_TRANSLATION_API`). The
shadow service does not start unless that setting is `false`, and it is
off where this comparison is run. So a comment stored with a language
means the setting changed under the comparison, and the handler would no
longer store what Node stores: a finding, not noise. If it is ever switched
on deliberately, every stored comment will read as a disagreement until the
handler stores a language too.

Two of the design's stop conditions are not this tool's to see: a line found
to carry text, a participant or a vote value (the observer's own tests hold
that), and the vote shadow's coverage or latency worsening once comments are
copied (read the vote route's report before and after; the tool compares no
two runs).

### The minimum counts

Enough evidence is a count of judged observations for each class. No number
of days stands in for it, and a class below its minimum makes the verdict
TOO LITTLE EVIDENCE, never PASS.

| Class | Minimum | Why this number |
|---|---|---|
| Observed copies | 1,000 | the admitted share and the reasons: a share of 1,000 is known to about three percentage points |
| Comments the handler would store, judged against Node | 300 | with none disagreeing, the disagreement rate is under 1 % with 95 % confidence (three divided by the count). About one comment in six is of this kind. Comments under strict moderation are not among them |
| Comments under strict moderation, judged against Node | 300, printed and not required | the count a live handler that also sends the moderators' email would want; the live handler at this commit hands them back, so the verdict does not wait for it |
| Stored comments read back and judged (those, and the ones under strict moderation) | 600 | under 0.5 % by the same rule. About two comments in three are read back |
| Authors' votes compared | 300 | under 1 %. A vote read with the wrong sign would differ on every line at once |
| Would-be duplicates judged against Node | 20 | duplicates are rare, so this bounds nothing tightly (15 %); it says the lookup met real traffic |

A would-be 403 for a closed conversation has no minimum: there are too few
to wait for, and their count is printed.

### Its verdicts

- **STOP**: remove `commentsShadow` until what stopped it is explained.
- **TOO LITTLE EVIDENCE**: a class is below its minimum, or a criterion could
  not be evaluated: a query refused, cut off or withheld; a stop-rule metric
  not read for the window; or a word on the shadow's lines that is in none
  of the tool's sets (a line that carries one is counted in no class, so one
  such word anywhere withholds the verdict until the tool knows it). The
  report names the classes. Every share in it is then a count, not a result.
- **EXAMINE**: enough evidence and no stop, and a threshold missed: coverage
  below 99.5 % of copied comments, the copy's cost, admission above 100 ms
  at p99 or any `admission_timeout`, an observation with no Node line whose
  would-be answer is not the status nginx saw, or more than 5 % of a judged
  class not known.
- **PASS**: every minimum reached, no disagreement, no threshold missed.

### What the comment report cannot show

- **Which comment.** No line carries a comment number. Node's stored comment
  is found by its text, never by its number, and a would-be duplicate cannot
  be shown to be the comment Node refused.
- **Which conversations.** An admitted copy's line names its conversation,
  and the report says how many conversations the admitted copies span, as a
  criterion that is reported with no threshold. No class is counted by
  conversation: a disagreement is not placed in one, and a copy handed back
  before it is admitted names none.
- **A comment Node stored under a different text.** It is looked for by the
  text the handler parsed and not found. It reads only as `absent` beside
  Node's 200; how the two texts differ is not shown.
- **Email and notifications.** The moderators' email for a comment awaiting
  moderation, the notification task and the author's last-interaction time
  are not read.
- **What Node did besides answer.** Whether Node created the participant,
  and what Node took the conversation's moderation to be, are not paired
  with the shadow's reading: Node writes no line of its own for a comment.
- **The write.** Observe mode stores nothing: the insert, the comment's
  number, the wait for the comment-number lock, a duplicate arriving between
  admission and the insert, the author's vote as a write and the reply
  deadline are not covered.
- **Rare texts and votes.** Texts at the length limit, with surrogates,
  control characters or surrounding spaces, and an author's vote other than
  agree, hardly occur in real comments.
- **Requests Node refused before its router.** Their access line names no
  route; they are counted as observations with no Node line and never
  judged. Only where nginx's status for one is not what the handler would
  answer does the report say so (EXAMINE).

## A field a line does not carry

Most of a join's lines lack most of its fields: nginx's lines carry no
`outcome`, the shadow's no `http.status_code`, a would-serve observation no
`reason`, an observation of a row that is not Node's own no `node_txt`. What
Logs Insights does with a condition on such a field was measured in the
production account on 2026-11-19, against counts taken by hand:

- **An empty string is no field.** nginx writes an empty upstream status as
  `""`; the mirror query's row for those copies came back with no
  `mirror_upstream_status` at all.
- **In `fields` and inside a `stats` aggregate, an `and` or `or` with an
  absent operand and a true one is absent.**
  `outcome = "would_serve" or reason = "strict_moderation"` was absent on
  each of 275 would-serve lines (true or absent) and true on the 20 lines
  carrying both; `admitted = 1 and` that `or` was absent on the same 275.
- **A `sum()` none of whose lines has a value is no value**, left out of the
  row, not 0; a sum of falses is 0; a sum of absent and true values counts
  the trues.
- **In a `filter`, an `or` with a true operand keeps the line** though
  another operand tests a field it lacks: every Node access line the filters
  name is read.

Three rules were not measured:

- an `and` with a false operand and an absent one: absent, or false;
- an `or` with a false operand and an absent one and no true one: absent,
  or false;
- a `sum()` whose lines give false and absent values and no true one: 0, or
  no value.

The production run's join printed "the shadow's host absent 0" where there
were 2, from a count that tested each copy's upstream-status sum
(`message = "shadow_mirror" and mirror_upstream_status like /[0-9]/`)
against 0. That rules out only one combination, `false and <absent>` false
together with such a sum 0; it does not say which of the other readings
holds.

The tests' evaluator (`eval.rs`) reads lines the same way, and reads each
of the three unmeasured rules either way (`Reading`): the whole suite is
run under all eight readings (`POLIS_SHADOW_READING`, for example
`and-false,sum-absent`; unset is the evaluator's own), and one test runs
every query of both routes, over fixtures holding every class, under all
eight and requires the same counts. So no count depends on a rule nobody
measured. The queries follow from it. A sum's condition is an `and` of
tests (true only where every field it tests is there), or an `or` only
where every operand's field is on every line that can make it true. A
first-stage count is tested against 1, never against 0, unless it counts
`message`, which every line carries: on a request's other lines a count of
any other field gives false or absent values, and whether their sum is 0
or no value is one of the unmeasured rules. What would need an `or` across
fields some lines lack, or a test against 0, is counted as terms that
cannot overlap and added or taken away in the report. In particular:

- the stored comments read back (`rb`) are named by `outcome` and
  `admitted`, which every observation line carries;
- a stored comment that differs is two counts, no row of Node's own
  (`b_gone`) and Node's own row stored otherwise (`b_ownd`, whose five
  fields every line naming Node's own row carries);
- the copies not sent are the copies nginx logged (`mirrored`), less those
  with its status 204 (`mirrored_204`) for the shadow's host absent, each
  less the copied ones among them (`copied`, `copied_204`): never
  `n_copied = 0` or `n_mirror_204 = 0`.

## Unproven in a given account

The comment route's join also uses `min()` and an `or` of conditions inside
an `and` inside a `sum()`, and both routes use `bin(5m)`. Whether Logs
Insights limits the rows of a first `stats` stage is not known; the slices
make it not matter.

The queries use two `stats` stages, `sum()` of conditions, `in [...]` inside a
`sum()`, `like` inside a `sum()`, `toMillis(@timestamp)`, `count_distinct`, and
percentiles of a quoted number (`edge_upstream_s`). The tests run the same
queries through an evaluator with Logs Insights' semantics (`eval.rs`:
JSON fields flattened with dots, a JSON `null` and an empty string treated
as absent, and an absent field read as above). Where an account behaves
differently, the tool is built to report the query as refused or to
withhold the join (each slice's total against `edge_bins`). A difference in
how a condition on an absent field is summed, or in how a boolean is
returned, would pass both checks: one did, until it was measured (above).
So the first run in another account is to be checked against counts taken
by hand.

## Adding a route

A shadowed route is an entry in `route.rs` (`Route`: its selector name, route
string, method, path and kind). The filters are built from those names, and
the allowlist test runs over every entry's queries. A route whose lines carry
other fields than an existing kind's gets a query set and a report of its own,
as comments have (`route_comments.rs`, `report_comments.rs`).
