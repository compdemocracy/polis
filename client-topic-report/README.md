# The topic report page

`/report_polis2_beta/<report id>`: how the opinion groups of a conversation
differ, its collective statements, and every topic by importance and
group-informed consensus. Every sentence carries the votes of the comments it
rests on. Under it:

- `/report_polis2_beta/<report id>/statement/<topic id>`: one collective
  statement, the comment behind each part, what had enough consensus and is not
  in it, and how it was generated. *Share* gives this address.
- `/report_polis2_beta/<report id>/unclustered_comments` shows every visible comment outside all topics, with votes and group comparisons.
- `/report_polis2_beta/<report id>/how`: how the report was generated.
- `/collective_statements_polis2_beta/<report id>`: every collective statement
  of the report as cards, with a link to the report. Its address is
  `STATEMENTS_PAGE` in `src/load.js`.

It is one static page (`dist/static/topic-report/`), which nginx serves at all
five. It has no library and loads nothing from another host. It reads one
document, `polis-topic-report/1`, from `GET /api/v3/delphi/topicReport`; what is
in it is in `queue-rs/polis-contracts/README.md`. While that route is off, or
nothing is stored, the page says so in one line.

## What it holds to

- **Numbers without text.** A topic with no narrative report or statement shows
  its numbers. The page writes no sentence about a topic in their place.
- **Any number of groups.** It says "all groups", and only of a comment every
  group leans the same way on (`same_side`). With one group it says "the group";
  how the groups differ needs two.
- **A comment is one symbol everywhere**: green for enough consensus on agreeing,
  a cross for enough on disagreeing, dark for not enough, empty for too few
  votes, a ring when it is in the statement. Its size is its importance.
- **The numbers are the document's.** The page works out only what orders or
  draws: the place of a comment with few votes in "Most important", and the
  interval behind a tick.
- **Comments taken out** since the report was made are not in the document, and
  a topic with none left is not shown.

## Files

| File | What it is |
| --- | --- |
| `src/load.js` | the addresses, the request, what each answer means |
| `src/report.js` | the document as the page reads it, and where a comment stands in words |
| `src/marks.js`, `src/charts.js` | the votes and the charts, as functions from counts to markup |
| `src/parts.js`, `src/groups.js`, `src/overview.js`, `src/statement.js`, `src/statements.js`, `src/unclustered.js`, `src/how.js` | the pages, as functions from a report to markup |
| `src/page.js` | the script: reads, draws, and answers what is chosen |

## Working on it

```
make check-client-topic-report     # Node 24.22.1, as hosted CI runs it
npm run build && node tools/serve.mjs ../queue-rs/polis-contracts/tests/fixtures/topic-report/three-groups.report.json
```

The Cypress spec is `e2e/cypress/e2e/self-contained/topic-report-page.cy.js`.

## Blocs preview

`/blocs_preview/<report id>` is a separate entry built to `dist/static/blocs`
by the same build and error-reporting pipeline. It reads only
`/api/v3/delphi/blocs`, optionally with a saved `version` digest, and makes no
external request. The route and nginx selector remain disabled by default.
`src/blocs.js` renders stored counts and sample votes; it never selects sets or
fits a projection. Its maps distinguish people from statements and keep group
geometry grey until a set is selected. Named agree/disagree choices determine
vote colours; pass rings and missing dashes remain distinct. The selected set
explains orientations, denominators and snapshot sampling. Native select
controls support keyboards; the layout stacks at phone widths.

Tests use only the synthetic `test/blocs.fixture.json`. The browser spec is
`e2e/cypress/e2e/self-contained/blocs-page.cy.js`.

## Unclustered comments

Take the comments in this report and remove the union of topic memberships
across all levels. The denominator is the visible comment count. Apply the
same comment orders as the topic lists, keeping the importance estimate
calculated on the whole report.

For a group, rank the stronger of agree and disagree by its smoothed share
`(count + 1) / (votes + 2)`, including passes in votes. For distinctiveness,
rank by the ratio of shares against all remaining groups pooled. Only rank a
side whose raw and smoothed shares both lead. These comparisons require ten
votes in the selected group and five on that side. Distinctiveness also
requires ten votes in the other groups combined. Show the raw counts and keep
all unranked comments at the end. These orders describe the votes recorded.
