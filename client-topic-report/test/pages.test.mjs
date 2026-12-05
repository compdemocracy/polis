import { test } from "node:test";
import assert from "node:assert/strict";
import { howPage } from "../src/how.js";
import { everyComment, overviewPage, topicBody, topicByTopic } from "../src/overview.js";
import { readDocument } from "../src/report.js";
import { statementPage } from "../src/statement.js";
import { absent, allPages, fixture, links, ownWords, textOf, withGroups } from "./fixtures.mjs";

const NAMES = ["three-groups.report", "three-groups.reader", "biodiversity.report"];
const documents = [...NAMES.map((n) => [n, fixture(n)]), ...[0, 1].map((n) => [`biodiversity with ${n} group(s)`, withGroups(fixture("biodiversity.report"), n)])];

for (const [name, doc] of documents) {
  test(`${name}: every page is whole, and speaks of all groups, never of both`, () => {
    const html = allPages(readDocument(doc));
    absent(html, /undefined|NaN|Infinity|\[object/);
    const text = textOf(allPages(readDocument(ownWords(doc))));
    absent(text, /\bnull\b|\bboth\b|the two groups/i);
    absent(text, /\b1 (comments|votes|people|seconds)\b/);
    absent(html, /\b(?:src|href)="(?!\/report_polis2_beta\/2fixture|#)/, "every link is to this page");
    for (const tag of ["div", "section", "p", "ul", "ol", "li", "span", "button", "figure", "article", "details"]) {
      assert.equal(html.split(new RegExp(`<${tag}[ >]`)).length, html.split(`</${tag}>`).length, `every ${tag} is closed`);
    }
  });
}

test("how the groups differ stands first, then the statements, then every topic", () => {
  const html = overviewPage(readDocument(fixture("three-groups.report")), links);
  const at = ['id="differ"', 'id="statements"', "data-scatter", 'id="table"', 'id="read"', 'id="made"'].map((s) => html.indexOf(s));
  assert.ok(at.every((v) => v > 0), String(at));
  assert.deepEqual(at.slice().sort((a, b) => a - b), at);
});

test("a topic with no text has its numbers alone", () => {
  const report = readDocument(ownWords(fixture("biodiversity.report")));
  const html = allPages(report);
  const text = textOf(html);
  assert.equal(report.statements.length + report.narratives.length, 0);
  absent(text, /narrative report|collective statement|model|Most important/i);
  absent(html, /data-share|data-order|data-scatter/);
  assert.equal(html.split('class="card gc"').length, 1, "no card without words for it");
  assert.match(text, /The comments most representative of the groups/);
  assert.match(text, /On 64 of the 154 comments, all groups agree/);
});

test("a topic with no text beside topics that have one", () => {
  const report = readDocument(fixture("three-groups.report"));
  const body = topicBody(report, links, report.topicById.get("0_1"));
  assert.doesNotMatch(body, /Narrative report|Collective statement/);
  assert.match(textOf(body), /3 comments on this topic/);
});

test("with fewer than two groups nothing is said about how they differ", () => {
  for (const n of [0, 1]) {
    const text = textOf(allPages(readDocument(ownWords(withGroups(fixture("biodiversity.report"), n)))));
    absent(text, /all groups|How the groups differ|sets the groups apart|opposite sides/i);
  }
});

test("a statement's own page: each part with its comment, what is not used, how it was generated", () => {
  const report = readDocument(fixture("three-groups.report"));
  const t = report.topicById.get("1_1");
  const text = textOf(statementPage(report, links, t));
  assert.match(text, /and more trees along the river\./);
  assert.match(text, /Build a car park on the river bank\./);
  assert.match(text, /Enough consensus to include, not in the statement: 1/);
  assert.match(text, /Job id 00000000-0000-4000-8000-000000000200/);
  assert.match(text, /100 tokens, 40 of them thinking/);
  assert.match(text, /3 are used; the model chose\./);
  assert.doesNotMatch(text, /The others/, "it is the only one");
});

test("statements that rest on a comment all groups disagree with have their own heading, beside others", () => {
  const doc = fixture("three-groups.report");
  const alone = overviewPage(readDocument(doc), links);
  assert.doesNotMatch(alone, /id="reject"/, "the only statement is under the first heading");
  const two = structuredClone(doc);
  const first = two.topics.find((t) => t.id === "0_1");
  first.statement = { ...two.topics.find((t) => t.statement).statement, topic: "0_1", sentences: [{ clauses: [{ text: "We want the water tested.", citations: [2] }] }], offered: [2, 4, 5] };
  const html = overviewPage(readDocument(two), links);
  assert.ok(html.indexOf('id="s-0_1"') < html.indexOf('id="reject"') && html.indexOf('id="reject"') < html.indexOf('id="s-1_1"'));
  assert.match(html, /This conversation has one\./);
});

test("what was taken out is counted, and its words are nowhere", () => {
  const stored = fixture("three-groups.report").comments.find((c) => c.id === 2).text;
  const report = readDocument(fixture("three-groups.reader"));
  assert.ok(!allPages(report).includes(stored));
  assert.match(textOf(howPage(report, links)), /the 9 that participants were shown.*Since then 1 comment was taken out of it/);
});

test("once a comment was taken out, a statement's page does not say what the model was given or used", () => {
  const report = readDocument(fixture("three-groups.reader"));
  const text = textOf(statementPage(report, links, report.topicById.get("1_1")));
  absent(text, /could go in|the model chose|All are used|This one has|Given/);
  assert.match(text, /Since then 1 comment was taken out of this report, with every sentence that rested on it\./);
});

test("that the statements are about what all groups agree on is said only where it is so", () => {
  const doc = fixture("three-groups.report");
  absent(textOf(overviewPage(readDocument(doc), links)), /are about those/, "a comment all groups disagree with is in the statement");
  doc.topics.find((t) => t.statement).statement.sentences.pop();
  assert.match(textOf(overviewPage(readDocument(doc), links)), /The collective statements are about those\./);
});

test("the orders offered are those that mean something", () => {
  const orders = (doc) => [...everyComment(readDocument(doc), readDocument(doc).topics[0], "agreed", () => "").matchAll(/data-comments="([a-z]+)"/g)].map((m) => m[1]);
  assert.deepEqual(orders(fixture("three-groups.report")), ["important", "agreed", "divided"]);
  assert.deepEqual(orders(fixture("biodiversity.report")), ["agreed", "divided"]);
  assert.deepEqual(orders(withGroups(fixture("biodiversity.report"), 1)), ["agreed"]);
  assert.deepEqual(orders(withGroups(fixture("biodiversity.report"), 0)), ["voted"]);
});

test("one of everything is said as one", () => {
  const doc = fixture("three-groups.report");
  doc.topics = doc.topics.filter((t) => t.id === "0_2").map((t) => ({ ...t, inside: null }));
  doc.comments = doc.comments.filter((c) => c.id === 6);
  doc.groups.forEach((g) => (g.representative = []));
  doc.how_groups_differ = null;
  absent(textOf(allPages(readDocument(doc))), /\b1 (comments|topics|votes)\b/);
});

test("people's and a model's words are text, never markup", () => {
  const doc = fixture("three-groups.report");
  const evil = '<img src=x onerror="alert(1)">';
  doc.conversation.title = evil;
  doc.comments.forEach((c) => (c.text = evil));
  doc.groups.forEach((g) => (g.label = evil));
  doc.topics.forEach((t) => {
    t.name = evil;
    t.also.forEach((a) => (a.name = evil));
    for (const text of [t.narrative, t.statement].filter(Boolean)) {
      Object.assign(text.made, { job_id: evil, provider: evil, model: evil, effort: evil, prompt_sha256: evil, numbers_sha256: evil, instructions: { version: evil, sha256: evil } });
    }
    if (t.statement) t.statement.sentences.forEach((s) => s.clauses.forEach((c) => (c.text = evil)));
    if (t.narrative) {
      t.narrative.lead.clauses.forEach((c) => (c.text = evil));
      t.narrative.paragraphs.forEach((p) => {
        p.title = evil;
        p.sentences.forEach((s) => s.clauses.forEach((c) => (c.text = evil)));
      });
    }
  });
  doc.how_groups_differ.groups.forEach((g) => {
    g.group = evil;
    g.sentences.forEach((s) => s.clauses.forEach((c) => (c.text = evil)));
  });
  Object.assign(doc.how_groups_differ.made, { job_id: evil, model: evil });
  Object.assign(doc.run, { job_id: evil, topic_model: evil });
  const html = allPages(readDocument(doc));
  assert.ok(html.includes("&lt;img"));
  assert.doesNotMatch(html, /<img/i);
  assert.doesNotMatch(html, /="[^"]*"alert/);
});

test("topic by topic has every topic, with its statement and narrative report where it has them", () => {
  const report = readDocument(fixture("three-groups.report"));
  const html = topicByTopic(report);
  assert.equal(html.split('<article class="tp"').length - 1, 4);
  assert.equal(html.split('<section class="st">').length - 1, 1);
  assert.equal(html.split('<details class="rep">').length - 1, 1);
});
