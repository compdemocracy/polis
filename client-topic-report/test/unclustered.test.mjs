import { test } from "node:test";
import assert from "node:assert/strict";
import { fixture, links, withGroups } from "./fixtures.mjs";
import { readDocument } from "../src/report.js";
import { groupChoice, rows, unclustered, unclusteredPage } from "../src/unclustered.js";

const ids = (html) => [...html.matchAll(/data-row="(\d+)"/g)].map((m) => Number(m[1]));

test("subtract the union of all topics, regardless of thresholds, generation, overlap or level", () => {
  const doc = fixture("biodiversity.report");
  const assigned = new Set(doc.topics.flatMap((t) => t.comments));
  const expected = doc.comments.filter((c) => !assigned.has(c.id)).map((c) => c.id);
  assert.equal(expected.length, 29);
  const report = readDocument(doc);
  const before = report.comments.map((c) => c.id);
  const outside = unclustered(report);
  assert.deepEqual(outside.map((c) => c.id), expected);
  const html = unclusteredPage(report, links);
  assert.match(html, /29 of 154/);
  assert.doesNotMatch(html, /Most important|class="im"/);
  for (const order of ["agreed", "divided", "held-0", "distinct-1"]) {
    const actual = ids(rows(report, outside, order));
    assert.equal(actual.length, expected.length);
    assert.deepEqual(new Set(actual), new Set(expected));
  }
  assert.deepEqual(report.comments.map((c) => c.id), before);
  const [a, b, c] = report.comments;
  report.topics = [{ comments: [a, b], included: [] }, { comments: [b, c], included: [b] }];
  assert.deepEqual(unclustered(report), report.comments.slice(3));
});

test("when everything is placed, or nothing visible, no chart or controls", () => {
  for (const name of ["three-groups.report", "three-groups.reader"]) {
    const report = readDocument(fixture(name));
    const html = unclusteredPage(report, links);
    assert.match(html, /Every comment in this report belongs to a topic/);
    assert.doesNotMatch(html, /<figure|<button|<select|data-row/);
    assert.match(unclusteredPage({ ...report, comments: [], topics: [] }, links), /no comments in this report/);
  }
});

test("zero or one group omits unsupported orders, missing topics leave every visible comment", () => {
  for (const n of [0, 1]) {
    const doc = withGroups(fixture("biodiversity.report"), n);
    const html = unclusteredPage(readDocument({ ...doc, topics: [] }), links);
    assert.equal(ids(html).length, doc.comments.length);
    assert.doesNotMatch(html, /Most divided|<select/);
    assert.equal(html.includes("<figure"), n === 1);
    assert.match(html, n ? /Most agreed/ : /Most votes/);
  }
});

test("the report's importance order, escaped words, numerator alone emphasized and capture notice", () => {
  const doc = fixture("three-groups.report");
  doc.conversation.title = "<script>Title</script>";
  doc.comments[0].text = '<img onerror="alert(1)">';
  doc.groups[0].label = "<svg onload=alert(1)>";
  doc.topics = [];
  const report = readDocument(doc);
  const html = unclusteredPage(report, links);
  assert.doesNotMatch(html, /<img|<script|<svg onload/);
  assert.match(html, /&lt;img/);
  assert.match(html, /class="freshness"/);
  assert.match(html, /<span class="im"><b>30<\/b> of 157<\/span>/);
  assert.match(html, /data-comments="important" aria-pressed="true"/);
  assert.deepEqual(ids(html), report.comments.slice().sort((a, b) => b.steady - a.steady || b.voters - a.voters).map((c) => c.id));
});

test("a group's strongest side and its most distinctive side can differ, with all other groups pooled", () => {
  const report = { groups: ["A", "B", "C"].map((label) => ({ label })) };
  const c = { g: [[11, 5, 4, 20], [17, 1, 2, 20], [10, 0, 0, 10]] };
  const common = groupChoice(report, c, 0, false);
  assert.equal(common.label, "Agree · A 11 of 20 · Other groups 27 of 30");
  assert.equal(common.score, 12 / 22);
  const distinctive = groupChoice(report, c, 0, true);
  assert.equal(distinctive.label, "Disagree · A 5 of 20 · Other groups 1 of 30");
  assert.equal(distinctive.score, (6 / 22) / (2 / 32));
});

test("sparse comparisons sort last and ties keep every comment", () => {
  const report = readDocument(fixture("three-groups.report"));
  const [a, b, c] = report.comments;
  a.g = [[9, 0, 0, 9], [12, 1, 0, 13], [4, 0, 0, 4]];
  b.g = [[5, 1, 4, 10], [2, 1, 0, 3], [4, 0, 0, 4]];
  c.g = [[4, 4, 2, 10], [2, 1, 0, 3], [7, 0, 0, 7]];
  assert.equal(groupChoice(report, a, 0, false).score, -1);
  assert.equal(groupChoice(report, b, 0, false).score, 0.5);
  assert.equal(groupChoice(report, b, 0, true).score, -1);
  assert.equal(groupChoice(report, c, 0, true).score, -1);
  const sparse = rows(report, [a, b, c], "held-0");
  assert.equal(ids(sparse)[0], b.id);
  assert.equal(ids(sparse).length, 3);
});

test("only offer a distinctive side when its raw and smoothed shares both lead", () => {
  const report = readDocument(fixture("three-groups.report"));
  report.topics = [];
  const [c] = report.comments;
  report.comments = [c];
  c.g = [[5, 0, 5, 10], [10, 0, 0, 10], [0, 0, 0, 0]];
  const html = unclusteredPage(report, links);
  assert.match(html, /Widely held in A/);
  assert.doesNotMatch(html, /Distinctive of A/);
  assert.match(html, /Distinctive of B/);
  c.g = [[5, 0, 15, 20], [26, 0, 74, 100], [0, 0, 0, 0]];
  assert.equal(groupChoice(report, c, 0, true).score, 0);
});
