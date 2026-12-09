import { test } from "node:test";
import assert from "node:assert/strict";
import { howPage } from "../src/how.js";
import { bars, evidence } from "../src/marks.js";
import { everyComment, overviewPage, topicBody } from "../src/overview.js";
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
  absent(text, /comments, all groups agree/);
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

test("how many comments all groups agree on is not said, nor that the statements are about those", () => {
  const doc = fixture("three-groups.report");
  const without = structuredClone(doc);
  without.topics.find((t) => t.statement).statement.sentences.pop();
  for (const d of [doc, without, fixture("biodiversity.report")]) {
    const html = overviewPage(readDocument(d), links);
    absent(textOf(html), /comments, all groups agree|are about those/);
    absent(html, /class="after"/);
  }
});

test("the top of the page: no order to choose; the group voting mini graphic chooser stands after how the groups differ", () => {
  const html = overviewPage(readDocument(fixture("three-groups.report")), links);
  absent(html, /data-order|class="order"|Order of the page/);
  absent(textOf(html), /Statements first|Topic by topic|Votes after a sentence/);
  assert.match(html, /<p class="label">Group voting mini graphic<\/p><div class="seg mgs">/);
  assert.match(html, /data-colours="cvd"/, "the colours stay");
  assert.equal(html.split("data-drawing=").length - 1, 3, "rows, lanes and pile stay");
  const header = html.slice(html.indexOf('<header class="top"'), html.indexOf("</header>"));
  assert.match(header, /data-colours="cvd"/, "the colours stay at the top");
  absent(header, /data-drawing|mini graphic/, "the chooser has left the top");
  const chooser = html.indexOf('<div class="mgc"');
  const differEnds = html.indexOf("</section>", html.indexOf('id="differ"'));
  assert.ok(differEnds > html.indexOf("The comments most representative of the groups"));
  assert.ok(chooser > differEnds && chooser < html.indexOf('id="statements"'), "just after how the groups differ");
});

test("one arrangement of the page: no topic by topic", () => {
  for (const name of NAMES) {
    const html = overviewPage(readDocument(fixture(name)), links);
    absent(html, /data-view|class="tps"|class="tp"|Topics, most (important|consensus) first/);
  }
});

test("how the groups differ: no group order, no legend, one kind of line, the mini graphic in each row, split over the middle", () => {
  const report = readDocument(fixture("three-groups.report"));
  const html = overviewPage(report, links);
  const differ = html.slice(html.indexOf('id="differ"'), html.indexOf("</section>", html.indexOf('id="differ"')));
  absent(textOf(differ), /above Group|clearly on opposite sides|not clearly|where each group stands|too few votes to say|said important: of/);
  absent(differ, /class="lg ll"|class="lk|class="intro"/);
  absent(textOf(differ), /People are in a group because of how they voted/);
  assert.match(differ, /<span class="ax3"><i>← disagree<\/i><i class="mid">split<\/i><i>agree →<\/i><\/span>/);
  assert.equal(differ.split('<span class="lane" data-lane=').length - 1, differ.split('class="lane').length - 1, "every barbell line is the same");
  assert.match(textOf(differ), /% agree.*% disagree/);
  const rows = [...differ.matchAll(/<li class="lr big">([\s\S]*?)<\/li>/g)].map((m) => m[1]);
  assert.ok(rows.length > 0);
  for (const row of rows) {
    absent(textOf(row), /\d+ agree, \d+ disagree|\d+ pass/, "the counts are in the picture, not in words");
    assert.match(row, /<span class="pic" data-picture="\d+"><svg class="mg mg-rows"/);
    assert.match(row, /<span class="im"><b>[\d,]+<\/b> of [\d,]+<\/span>/);
    assert.match(row, /aria-label="[^"]*Group [A-Z]: \d+ agree, \d+ disagree, \d+ pass\./, "the counts are still spoken");
  }
  assert.match(differ, /<span class="im">said important<\/span>/, "the column head is unchanged");
});

test("a row of the comments most representative of the groups opens to its bars alone; elsewhere an opened comment keeps its text, status and number", () => {
  const report = readDocument(fixture("three-groups.report"));
  for (const c of report.comments) {
    const row = textOf(bars(report, c, "span"));
    absent(row, /consensus to include|too few votes|important to|comment \d/);
    assert.ok(!row.includes(c.text), "no repeated comment text");
    const opened = textOf(evidence(report, c));
    assert.match(opened, /consensus to include|too few votes/);
    assert.match(opened, new RegExp(`comment ${c.id}`));
  }
});

test("the topics table: each row has the topic's mini chart; no above or below the line", () => {
  const report = readDocument(fixture("biodiversity.report"));
  const page = overviewPage(report, links);
  const html = page.slice(page.indexOf('id="table"'), page.indexOf('id="read"'));
  absent(html, /class="strip"|Above the line|Below:|on the same side|opposite sides/);
  for (const t of report.topics) assert.match(html, new RegExp(`<span class="swarm mini" data-swarm="${t.id}" data-mini></span>`));
  assert.match(textOf(html), /Each dot is a comment\. Dashed: the inclusion threshold/);
});

test("the topics table: a topic with no narrative report and no collective statement says, in words alone, that it can be generated", () => {
  let without = 0;
  for (const name of NAMES) {
    const report = readDocument(fixture(name));
    const page = overviewPage(report, links);
    for (const t of report.topics) {
      const at = page.indexOf(`id="t-${t.id}"`);
      const cell = page.slice(page.indexOf('<span class="c-l">', at), page.indexOf("</button>", at));
      if (t.narrative || t.statement) {
        absent(cell, /Anthropic/);
        assert.match(cell, /Narrative report|Collective statement/);
      } else {
        assert.equal(cell, '<span class="c-l"><span>Generate this with your Anthropic key</span></span>', "plain words: no link, no button, no key box");
        without++;
      }
    }
  }
  assert.ok(without > 0);
});

test("the statement's own page calls its sources citations; the how page says collective statements", () => {
  const report = readDocument(fixture("three-groups.report"));
  const page = statementPage(report, links, report.topicById.get("1_1"));
  assert.match(page, /<h2>Citations<\/h2><ol class="trace">/);
  absent(textOf(page), /Each part and the comment it comes from/);
  const how = textOf(howPage(report, links));
  assert.match(how, /Narrative generation: collective statements/);
  absent(how, /generated the statements/);
  assert.match(how, /Narrative generation: narrative reports/);
});

test("the how page's step titles name what ran, never a model; the model is in the step", () => {
  const report = readDocument(fixture("three-groups.report"));
  const page = howPage(report, links);
  const titles = [...page.matchAll(/<h2>(.*?)<\/h2>/g)].map((m) => m[1]);
  for (const t of ["Topic identification", "Topic statistics", "Narrative generation: group differences", "Narrative generation: narrative reports", "Narrative generation: collective statements"]) assert.ok(titles.includes(t), t);
  for (const t of titles) absent(t, /Opus|Sonnet|Haiku|claude|generated/i);
  absent(textOf(page), /A pipeline found the topics|A program counted/);
  for (const t of titles.filter((t) => t.startsWith("Narrative generation: "))) {
    const body = page.slice(page.indexOf(`<h2>${t}</h2>`) + t.length + 9);
    assert.match(body, /^<p>Model: [^<]+<\/p>/, t);
  }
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

