import { test } from "node:test";
import assert from "node:assert/strict";
import { lane, lettersAt } from "../src/groups.js";
import { interval } from "../src/marks.js";
import { finding, method, notUsed, readDocument, status, votesAxis } from "../src/report.js";
import { days, modelName, smart } from "../src/words.js";
import { MINI_HEIGHT, scatter, swarm } from "../src/charts.js";
import { fixture, withGroups } from "./fixtures.mjs";

const town = readDocument(fixture("three-groups.report"));
const nature = readDocument(fixture("biodiversity.report"));

test("topics keep the document's order, and their counts are those of their comments", () => {
  const doc = fixture("biodiversity.report");
  assert.deepEqual(nature.topics.map((t) => t.id), doc.topics.map((t) => t.id));
  doc.topics.forEach((t, i) => assert.equal(nature.topics[i].votes, t.votes));
  assert.equal(nature.votes, doc.totals.votes);
  assert.equal(nature.topics[0].name, "Biodiversity Management and Policy", "the number a run put in front of the name is not shown");
});

test("where a comment stands is said as the votes allow", () => {
  const of = (id) => status(town, town.byId.get(id));
  assert.equal(of(2), "enough consensus to include: all groups agree");
  assert.equal(of(1), "enough consensus to include: all groups disagree");
  assert.equal(of(6), "too few votes from some group to include");
  assert.equal(of(3), "not enough consensus to include");
  // Enough consensus, and one group leans the other way: the page does not say that all agree.
  const leans = town.byId.get(5);
  assert.equal(leans.kind, "yes");
  assert.equal(leans.sameSide, false);
  assert.equal(of(5), "enough consensus to include");
});

test("what had enough consensus, as one sentence", () => {
  const t = town.topicById.get("1_1");
  assert.equal(finding(town, t), "4 of 5 comments on this topic had enough consensus amongst all groups to include, 1 of them because all groups disagree");
  assert.equal(finding(town, town.topicById.get("0_2")), "The one comment on this topic did not have enough consensus amongst all groups to include");
  assert.deepEqual(notUsed(t).map((c) => c.id), [5]);
  const many = { ...t, statement: { ...t.statement, offered: [2, 1, 4] }, cites: [2, 1, 4] };
  assert.match(finding(town, many), /\. The 3 most important are in the statement$/);
  assert.match(finding(town, { ...many, cites: [2, 1] }), /\. The 3 most important could go in the statement$/);
});

test("with one group, what had enough consensus is said as before, never of all groups", () => {
  const one = readDocument(withGroups(fixture("biodiversity.report"), 1));
  for (const t of one.topics) {
    assert.match(finding(one, t), /had high enough consensus to include|did not have high enough consensus to include/);
    assert.doesNotMatch(finding(one, t), /amongst all groups/);
  }
});

test("where nobody could say important, what chose is consensus", () => {
  const doc = fixture("three-groups.report");
  doc.order = "consensus";
  const t = doc.topics.find((x) => x.statement);
  t.statement.offered = t.statement.offered.slice(0, 3);
  const report = readDocument(doc);
  assert.match(finding(report, report.topicById.get(t.id)), /\. The 3 with the most consensus (are in|could go in) the statement$/);
  assert.doesNotMatch(finding({ ...report, heldBack: 1 }, report.topicById.get(t.id)), /The 3/, "not once a comment was taken out");
});

test("the groups' letters never cover one another and stay on their lane, at every width", () => {
  for (const shares of [[0.5, 0.5], [0.02, 0.98], [0.9, 0.95, 0.99, 0.97, 0.94], [0, 0.1, 0.2, 0.3, 0.4], [0.5, 0.62, 0.74, 0.86, 1], [1, 1, 1]]) {
    for (const W of [100, 108, 240, 330]) {
      const at = lettersAt(shares, W);
      assert.deepEqual(at.map((p) => p.i).sort(), shares.map((_, i) => i));
      const x = at.map((p) => p.x);
      assert.ok(Math.min(...x) >= 0 && Math.max(...x) <= W, `${shares} on ${W}: ${x}`);
      for (let i = 1; i < x.length; i++) assert.ok(x[i] - x[i - 1] >= 18 - 1e-9, `${shares} on ${W}: ${x}`);
    }
  }
  assert.deepEqual(lettersAt([0.1, 0.8], 200).map((p) => p.x), [20, 160], "where there is room, at its share");
  assert.equal(lane(town, town.byId.get(3), 240).split('class="ab"').length - 1, 3);
});

test("a comment taken out after the report was made is nowhere, and a topic with none left is not shown", () => {
  const doc = fixture("three-groups.reader");
  const report = readDocument(doc);
  assert.equal(report.heldBack, 1);
  assert.equal(report.byId.has(2), false);
  const without = structuredClone(doc);
  without.comments = without.comments.filter((c) => c.id !== 6);
  for (const t of without.topics) t.comments = t.comments.filter((id) => id !== 6);
  assert.equal(without.topics.filter((t) => t.comments.length === 0).length, 1);
  assert.equal(readDocument(without).topics.some((t) => t.name === "Events"), false);
});

test("the votes axis is one for the conversation and holds its every comment", () => {
  assert.deepEqual(votesAxis([9, 106, 278]), { lo: 8, hi: 300, ticks: [10, 30, 100, 300] });
  assert.deepEqual(votesAxis([36, 395]), { lo: 24, hi: 1000, ticks: [30, 100, 300, 1000] });
  assert.deepEqual(votesAxis([1, 12]), { lo: 0.8, hi: 30, ticks: [1, 3, 10, 30] });
  for (const voters of [[1], [0], [5], [300, 300], [2000000]]) {
    const { lo, hi, ticks } = votesAxis(voters);
    assert.ok(lo < hi && ticks.length, JSON.stringify([voters, lo, hi, ticks]));
    assert.ok(Math.max(...voters) <= hi);
  }
});

test("the interval behind a tick is that of Beta(agree + 1, disagree + 1)", () => {
  // scipy.stats.beta.ppf([0.05, 0.95], 2, 2), (11, 1) and (49, 49)
  for (const [a, d, lo, hi] of [[1, 1, 0.13535, 0.86465], [10, 0, 0.76160, 0.99535], [48, 48, 0.41733, 0.58267]]) {
    const got = interval(a, d, 0.05);
    assert.ok(Math.abs(got[0] - lo) < 5e-4 && Math.abs(got[1] - hi) < 5e-4, `${a}, ${d}: ${got}`);
  }
});

const dots = (svg) => (svg.match(/<circle class="pt2 /g) || []).length;
test("every comment of a topic is one dot on its chart and one in the table, on its side of the threshold", () => {
  for (const report of [town, nature, readDocument(withGroups(fixture("biodiversity.report"), 1))]) {
    for (const t of report.topics) {
      const mini = swarm(report, t, 250, { cites: t.cites, mini: true });
      assert.equal(dots(mini), t.comments.length);
      for (const W of [320, 900]) {
        const svg = swarm(report, t, W, { cites: t.cites, numbered: true });
        assert.equal(dots(svg), t.comments.length);
        const [left, right] = [...svg.matchAll(/class="th2" x1="([0-9.]+)"/g)].map((m) => +m[1]);
        for (const [, kind, x] of svg.matchAll(/<circle class="pt2 (yes|no|not)" cx="([0-9.-]+)"/g)) {
          assert.ok(kind === "yes" ? +x > right : kind === "no" ? +x < left : +x > left - 1 && +x < right + 1, `${kind} at ${x}, between ${left} and ${right}`);
        }
      }
    }
  }
});

test("the mini version in the table is the topic's own chart, small: its dots, threshold and scale, and no words and no line along its bottom", () => {
  for (const report of [town, nature]) {
    for (const t of report.topics) {
      const full = swarm(report, t, 250, { cites: t.cites });
      const mini = swarm(report, t, 250, { cites: t.cites, mini: true });
      assert.equal(dots(mini), dots(full));
      assert.equal(mini.split('class="th2"').length, 3, "both inclusion threshold lines");
      assert.equal(mini.split('class="tk"').length, full.split('class="tk"').length, "the same votes scale");
      assert.doesNotMatch(mini, /<text|data-dot|class="ar"/, "no words, no arrows, and its dots open nothing");
      assert.doesNotMatch(mini, /class="ax"/, "no line along its bottom");
      assert.match(full, /class="ax"/, "the full chart keeps its line");
      assert.match(mini, new RegExp(`^<svg viewBox="0 0 250 ${MINI_HEIGHT}" height="${MINI_HEIGHT}"`));
      assert.match(full, /data-dot=/);
    }
  }
});

test("the mini version has the full height of its row for every topic, few comments or many: 63 px, the row's cell of comments and votes", () => {
  assert.equal(MINI_HEIGHT, 63);
  const heights = new Set();
  for (const report of [town, nature]) for (const t of report.topics) heights.add(+/height="(\d+)"/.exec(swarm(report, t, 250, { cites: t.cites, mini: true }))[1]);
  assert.deepEqual([...heights], [63]);
});

test("the plot has every topic once, and its names do not lie on one another", () => {
  const svg = scatter(town, 1096, new Map(town.topics.map((t) => [t.id, t.place])), (words, size) => words.length * size * 0.55);
  for (const t of town.topics) assert.equal(svg.split(`<circle data-go="${t.id}"`).length, 2);
  assert.doesNotMatch(svg, /NaN|Infinity|undefined/);
});

test("words", () => {
  assert.equal(modelName("claude-opus-5-5"), "Opus 5.5");
  assert.equal(modelName("us.anthropic.claude-sonnet-5-5"), "Sonnet 5.5");
  assert.equal(modelName("claude-opus-5-20261001"), "Opus 5");
  assert.equal(modelName("example-model"), "example-model");
  assert.equal(method(town), "example-model, raw vote counts, aggregate statistics");
  assert.equal(method(nature), "Raw vote counts, aggregate statistics");
  assert.equal(smart(`"It's" ('so')`), "“It’s” (‘so’)");
  assert.equal(days(Date.UTC(2026, 9, 27), Date.UTC(2026, 10, 22)), "27 October to 22 November 2026");
  assert.equal(days(Date.UTC(2025, 11, 30), Date.UTC(2026, 0, 2)), "30 December 2025 to 2 January 2026");
  assert.equal(days(null, null), "");
});

test("every comment's dot on a chart, full or mini, is one size: importance sets no dot's size, and the chart does not speak of it", () => {
  let checked = 0;
  for (const report of [town, nature]) {
    for (const t of report.topics) {
      for (const [W, mini] of [[250, true], [320, false], [900, false]]) {
        const svg = swarm(report, t, W, { cites: t.cites, mini });
        const sizes = new Set([...svg.matchAll(/<circle class="pt2 (?:yes|no|not)" cx="[^"]+" cy="[^"]+" r="([0-9.]+)"/g)].map((m) => m[1]));
        assert.ok(sizes.size <= 1, `${t.id} at ${W}: ${[...sizes]}`);
        checked += sizes.size;
        assert.doesNotMatch(svg, /larger|important/);
      }
    }
  }
  assert.ok(checked > 10);
  assert.ok([town, nature].some((r) => r.byImportance && r.comments.some((c) => c.importance > 0)), "a fixture where importance is known");
});
