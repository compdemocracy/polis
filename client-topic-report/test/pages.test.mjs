import { test } from "node:test";
import assert from "node:assert/strict";
import { callout, ownMark } from "../src/groups.js";
import { howPage } from "../src/how.js";
import { bars, commentRows, evidence, meta, voteMark } from "../src/marks.js";
import { CONTENTS_TOPICS_AT_A_TIME, everyComment, firstOrder, firstOrdered, overviewPage, topicBody, topicOrders, TOPICS_AT_A_TIME } from "../src/overview.js";
import { readDocument } from "../src/report.js";
import { dotKinds, dotsLegend, FOLD, SIZES } from "../src/parts.js";
import { hasScatter, scatter } from "../src/charts.js";
import { statementPage } from "../src/statement.js";
import { statementsPage } from "../src/statements.js";
import { fromAddress } from "../src/load.js";
import { PROMPT_FILES, promptLinks } from "../src/how.js";
import { esc, pct, spelled } from "../src/words.js";
import { absent, allPages, fixture, links, ownWords, repeated, textOf, withGroups } from "./fixtures.mjs";

const NAMES = ["three-groups.report", "three-groups.reader", "biodiversity.report"];
const documents = [...NAMES.map((n) => [n, fixture(n)]), ...[0, 1].map((n) => [`biodiversity with ${n} group(s)`, withGroups(fixture("biodiversity.report"), n)])];

for (const [name, doc] of documents) {
  test(`${name}: every page is whole, and speaks of all groups, never of both`, () => {
    const html = allPages(readDocument(doc));
    absent(html, /undefined|NaN|Infinity|\[object/);
    // The heading of how the groups differ, and its contents entry, say how many groups there are, two included.
    const text = textOf(allPages(readDocument(ownWords(doc))).replace(/How the two groups differ(ed)?/g, ""));
    absent(text, /\bnull\b|\bboth\b|the two groups/i);
    absent(text, /\b1 (comments|votes|people|seconds)\b/);
    absent(html, /\b(?:src|href)="(?!\/report_polis2_beta\/2fixture|\/collective_statements_polis2_beta\/2fixture"|https:\/\/github\.com\/compdemocracy\/polis\/blob\/|#)/, "every link is to this page, but those to the files that wrote its texts");
    for (const tag of ["div", "section", "p", "ul", "ol", "li", "span", "button", "figure", "article", "details"]) {
      assert.equal(html.split(new RegExp(`<${tag}[ >]`)).length, html.split(`</${tag}>`).length, `every ${tag} is closed`);
    }
  });
}

test("the contents stand first, then how the groups differ, every topic with the plot of them in it, and how it was generated; the statements are inside their topics, not a part of their own", () => {
  const report = readDocument(fixture("three-groups.report"));
  const html = overviewPage(report, links);
  assert.ok(report.statements.length > 0);
  absent(html, /id="statements"|id="reject"|class="unit|id="s-/);
  for (const t of report.statements) assert.ok(topicBody(report, links, t).includes('<section class="statement">'), t.id);
  const at = ['id="contents"', 'id="differ"', 'id="table"', "data-scatter", 'id="made"'].map((s) => html.indexOf(s));
  assert.ok(at.every((v) => v > 0), String(at));
  assert.deepEqual(at.slice().sort((a, b) => a - b), at);
});

test("how to read it is gone, and its contents entry with it", () => {
  for (const [name, doc] of documents) {
    const html = overviewPage(readDocument(doc), links);
    absent(html, /id="read"|href="#read"|class="ev is-open"/, name);
    absent(textOf(html), /How to read it|Each bar is drawn twice|Choose any of them to read the comment|Violet is importance|People were put into groups|by nothing else|Each group counts the same here/, name);
  }
});

test("what sets the groups apart is gone, and its contents entry with it; nothing about the groups is left at the bottom", () => {
  let differ = 0;
  for (const [name, doc] of documents) {
    const html = overviewPage(readDocument(doc), links);
    absent(html, /id="groups"|<h2>The groups<\/h2>/, name);
    absent(textOf(html.slice(html.indexOf('id="table"'))), /sets the groups apart|How the ([a-z0-9]+ )?groups differ/, name);
    absent(html, /id="apart"|href="#apart"/, name);
    absent(textOf(html), /sets the groups apart|voted on most differently/, name);
    if (html.includes('id="differ"')) differ++;
  }
  assert.ok(differ > 0);
});

test("every topic in the table is open from the start, its collective statement before its narrative report; those beyond the first ten are hidden, their bodies drawn when shown", () => {
  let both = 0;
  let beyond = 0;
  for (const name of NAMES) {
    const report = readDocument(fixture(name));
    const page = overviewPage(report, links);
    firstOrdered(report).forEach((t, i) => {
      const shown = i < TOPICS_AT_A_TIME;
      const at = page.indexOf(`id="t-${t.id}" data-topic="${t.id}"><h3><button type="button" class="sr-h" aria-expanded="true">`);
      assert.ok(at > 0, t.id);
      assert.match(page.slice(page.lastIndexOf('<section class="sr', at), at), shown ? /^<section class="sr( full)? open" $/ : /^<section class="sr( full)? open" hidden $/, t.id);
      if (shown) assert.ok(page.includes(`<div class="sr-b">${topicBody(report, links, t)}</div></section>`), `${t.id}: its body is there, not hidden`);
      else {
        assert.ok(page.slice(at, page.indexOf("</section>", at)).endsWith('<div class="sr-b"></div>'), `${t.id}: hidden, its body not drawn yet`);
        beyond++;
      }
    });
    for (const t of report.topics.filter((t) => t.statement && t.narrative)) {
      const body = topicBody(report, links, t);
      both++;
      assert.ok(body.indexOf('<section class="statement">') >= 0 && body.indexOf('<section class="statement">') < body.indexOf('<h4 class="kind">Narrative report</h4>'), t.id);
      assert.ok(body.startsWith('<div class="in"><section class="statement">'), `${t.id}: the statement comes first`);
    }
  }
  assert.ok(both > 0);
  assert.ok(beyond > 0);
});

test("the contents: bold, at the top, each entry going to a part that is on the page", () => {
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = overviewPage(report, links);
    const nav = html.slice(html.indexOf('<nav class="toc" id="contents"'), html.indexOf("</nav>") + 6);
    assert.ok(nav.length > 6 && html.indexOf(nav) < html.indexOf('id="made"'), name);
    for (const [, id] of nav.matchAll(/href="#([^"]+)"/g)) assert.ok(html.includes(`id="${id}"`), `${name}: #${id}`);
    const top = [...nav.replace(/<ul class="sub">[\s\S]*?<\/ul>/g, "").matchAll(/<li><a href="[^"]*"(?: target="_blank" rel="noopener")?>([^<]*)/g)].map((m) => m[1].trim());
    const want = ["Overview", "How was this generated?", html.includes('id="differ"') && `How the ${spelled(report.groups.length)} groups differed`, "Every topic", report.topics.some((t) => t.narrative) && "Narrative reports", report.statements.length && "Collective statements"].filter(Boolean);
    assert.deepEqual(top, want, name);
    absent(nav, /href="#apart"|sets the groups apart/, name);
    assert.match(nav, new RegExp(`Every topic <small>${report.topics.length}</small>`), name);
    for (const t of report.topics) assert.ok(nav.includes(`<a href="#t-${t.id}">`), `${name}: topic ${t.id} listed`);
    absent(nav, /href="#s-|href="#statements"/, `${name}: no entry goes to a part of statements`);
    if (report.statements.length) assert.match(nav, new RegExp(`<a href="#t-${firstOrdered(report).find((t) => t.statement).id}">Collective statements <small>${report.statements.length}</small>`), name);
  }
});

test('the contents list every topic by name under "Every topic": ten at first, then "Show 10 more" and "Show all" where there are more', () => {
  assert.equal(CONTENTS_TOPICS_AT_A_TIME, 10);
  const MORE = '<div class="seg toc-more"><button type="button" data-toc-more>Show 10 more</button><button type="button" data-toc-all>Show all</button></div>';
  const every = (report) => {
    const html = overviewPage(report, links);
    const nav = html.slice(html.indexOf('<nav class="toc" id="contents"'), html.indexOf("</nav>") + 6);
    const at = nav.indexOf('<a href="#table">');
    return nav.slice(at, nav.indexOf("</li></ul>", at) + 10 + MORE.length);
  };
  const big = readDocument(fixture("biodiversity.report"));
  assert.ok(big.topics.length > CONTENTS_TOPICS_AT_A_TIME);
  const bigEvery = every(big);
  assert.match(bigEvery, new RegExp(`^<a href="#table">Every topic <small>${big.topics.length}</small></a><ul class="sub">`));
  const items = [...bigEvery.matchAll(/<li( hidden)?><a href="#t-([^"]+)">/g)];
  assert.deepEqual(items.map((m) => m[2]), firstOrdered(big).map((t) => t.id), "every topic, in the order they stand in at first");
  assert.deepEqual(items.map((m) => !!m[1]), firstOrdered(big).map((t, i) => i >= 10), "the first ten shown");
  assert.ok(bigEvery.endsWith("</ul>" + MORE), "the two controls under the list");
  const small = readDocument(fixture("three-groups.report"));
  assert.ok(small.topics.length <= CONTENTS_TOPICS_AT_A_TIME);
  const smallEvery = every(small);
  for (const t of small.topics) assert.ok(smallEvery.includes(`<li><a href="#t-${t.id}">`), t.name);
  absent(overviewPage(small, links), /data-toc-more|data-toc-all|<li hidden>/, "four topics: every one shown, no control");
});

test("the phone bar: back to the top, back to the part being read, and the table's own orders", () => {
  for (const name of NAMES) {
    const report = readDocument(fixture(name));
    const html = overviewPage(report, links);
    const bar = html.slice(html.indexOf('<div class="pbar" hidden>'));
    assert.ok(html.indexOf('<div class="pbar" hidden>') > html.indexOf("</main>"));
    assert.match(bar, /<button type="button" data-to="top">↑ Top<\/button><button type="button" data-to="section">↑ Section<\/button><label><span>Sort<\/span><select data-sort-select>/);
    assert.deepEqual([...bar.matchAll(/<option value="([a-z]+)">/g)].map((m) => m[1]), topicOrders(report).map(([key]) => key));
  }
});

test("a topic with no text has its numbers alone", () => {
  const report = readDocument(ownWords(fixture("biodiversity.report")));
  const html = allPages(report);
  // But for the buttons that generate them, with their tokens.
  const text = textOf(html.replace(/<button type="button" class="gen"[^>]*>[\s\S]*?<\/button>/g, ""));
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
    absent(text, /all groups|How the ([a-z0-9]+ )?groups differ|sets the groups apart|opposite sides/i);
  }
});

test("how the groups differ says how many groups there are, spelled, in its heading and in its contents entry", () => {
  const seen = new Set();
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = overviewPage(report, links);
    if (!html.includes('id="differ"')) continue;
    const n = report.groups.length;
    seen.add(n);
    assert.ok(html.includes(`<section id="differ"><h2>How the ${spelled(n)} groups differ</h2>`), name);
    assert.ok(html.includes(`<a href="#differ">How the ${spelled(n)} groups differed</a>`), name);
    absent(html, /How the groups differ/, name);
  }
  assert.deepEqual([...seen].sort(), [2, 3]);
  assert.equal(spelled(2), "two");
  assert.equal(spelled(3), "three");
});

test("inside an open topic every comment is closed at first, under its one control", () => {
  let checked = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    for (const t of report.topics.filter((t) => t.chart)) {
      const body = topicBody(report, links, t);
      assert.ok(body.includes(`<details class="every" data-every="${t.id}"><summary>Every comment in this topic (${t.comments.length})</summary><div></div></details>`), `${name}: ${t.id}`);
      absent(body, /<details[^>]* open/, `${name}: ${t.id}`);
      checked++;
    }
  }
  assert.ok(checked > 0);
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
  const alone = statementsPage(readDocument(doc), links);
  assert.doesNotMatch(alone, /id="reject"/, "the only statement is under the first heading");
  const two = structuredClone(doc);
  const first = two.topics.find((t) => t.id === "0_1");
  first.statement = { ...two.topics.find((t) => t.statement).statement, topic: "0_1", sentences: [{ clauses: [{ text: "We want the water tested.", citations: [2] }] }], offered: [2, 4, 5] };
  const html = statementsPage(readDocument(two), links);
  absent(overviewPage(readDocument(two), links), /id="reject"/);
  assert.ok(html.indexOf('id="s-0_1"') < html.indexOf('id="reject"') && html.indexOf('id="reject"') < html.indexOf('id="s-1_1"'));
  assert.match(html, /This conversation has one\./);
});

test("what was taken out is counted, and its words are nowhere", () => {
  const stored = fixture("three-groups.report").comments.find((c) => c.id === 2).text;
  const report = readDocument(fixture("three-groups.reader"));
  assert.ok(!allPages(report).includes(stored));
  assert.match(textOf(howPage(report, links)), /the 9 that participants were shown.*Since then 1 comment was taken out of it/);
});

test("how it was generated: the last two steps have no heading, and there is no line under the title", () => {
  for (const name of NAMES) {
    const report = readDocument(fixture(name));
    const html = howPage(report, links);
    absent(textOf(html), /What was checked|What another run would do|What ran, in order|records kept of it/, name);
    absent(html, /<h2><\/h2>/, name);
    assert.equal((html.match(/<p class="desc">/g) || []).length, 1, name);
    if (report.models.length) {
      const steps = html.split('<li id="step-').slice(1);
      for (const s of steps.slice(-2)) assert.ok(!s.includes("<h2>") && s.includes("<p>"), name);
      for (const s of steps.slice(0, -2)) assert.ok(s.includes("<h2>"), name);
    }
  }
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

test("the top of the page: no order to choose; the group voting mini graphic chooser stands right after how the groups differ, where how to read it was", () => {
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
  assert.equal(html.slice(differEnds, chooser), "</section>", "just after how the groups differ");
  assert.ok(chooser < html.indexOf('id="table"'));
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

test("a row of the comments most representative of the groups opens to its bars alone; elsewhere an opened comment keeps its text and status, and has no number", () => {
  const report = readDocument(fixture("three-groups.report"));
  for (const c of report.comments) {
    const row = textOf(bars(report, c, "span"));
    absent(row, /consensus to include|too few votes|important to|comment \d/);
    assert.ok(!row.includes(c.text), "no repeated comment text");
    const opened = textOf(evidence(report, c));
    assert.match(opened, /consensus to include|too few votes/);
    absent(opened, /comment \d/);
    absent(evidence(report, c), /class="dim">comment/);
  }
});

test("no comment anywhere shows its number: opened, in a list, in a numbered example or a citation", () => {
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = allPages(report);
    // A count, as in "1 comment 36 votes", is not a comment's number.
    absent(textOf(html), /\bcomment \d[\d,]*(?![\d,]| vote)/, name);
    absent(html, /class="dim">comment/, name);
    for (const c of report.comments) {
      absent(textOf(evidence(report, c)), /comment \d/, name);
      absent(textOf(meta(report, c)), /comment \d/, name);
      absent(textOf(commentRows(report, [c], true)), /comment \d/, name);
    }
  }
});

test("a comment opened from a sentence in a group card has no status line; opened anywhere else it has one", () => {
  const report = readDocument(fixture("three-groups.report"));
  for (const c of report.comments) {
    absent(evidence(report, c, false), /class="km-t"|consensus to include|too few votes/);
    assert.ok(evidence(report, c, false).includes(`<p class="ev-t">`), "its text stays");
    assert.match(evidence(report, c), /class="km-t"/);
  }
});

test("the topics table: each row has the topic's mini chart; no above or below the line", () => {
  const report = readDocument(fixture("biodiversity.report"));
  const page = overviewPage(report, links);
  const html = page.slice(page.indexOf('id="table"'), page.indexOf('id="made"')).replace(/<div class="sr-b">[\s\S]*?<\/div><\/section>(?=<section class="sr|<\/div>)/g, "");
  absent(html, /class="strip"|Above the line|Below:|on the same side|opposite sides/);
  for (const t of report.topics) assert.match(html, new RegExp(`<span class="swarm mini" data-swarm="${t.id}" data-mini></span>`));
  assert.match(textOf(html), /inclusion threshold ← all groups disagree all groups agree →/);
});

test("the topics table: each topic's name leads its row, with no number; the legend, the importance key with it, stands under the plot, above the orders and the column names", () => {
  let withImportance = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const page = overviewPage(report, links);
    const html = page.slice(page.indexOf('id="table"'), page.indexOf('id="made"')).replace(/<figure class="plate fig wide">[\s\S]*?<\/figure>/, "");
    absent(html, /class="rk"|<p class="key">/, name);
    for (const t of report.topics) assert.ok(html.includes(`id="t-${t.id}" data-topic="${t.id}"><h3><button type="button" class="sr-h" aria-expanded="true"><span class="nm">${esc(t.name)}`), `${name}: topic ${t.id} starts with its name`);
    assert.ok(html.includes('<div class="th" aria-hidden="true"><span>Topic</span>'), `${name}: the column names start with Topic`);
    const legend = html.indexOf('<ul class="lg ls">');
    if (!report.groups.length && !report.byImportance) {
      assert.equal(legend, -1, name);
      continue;
    }
    assert.ok(html.indexOf('<div class="bar2"><div class="tl"><ul class="lg ls">') >= 0, `${name}: the legend leads the bar of orders`);
    const end = html.indexOf("</ul>", legend);
    assert.ok(end < html.indexOf('class="seg sorts"') && end < html.indexOf('class="th"'), `${name}: the legend is above the orders and the column names`);
    const words = textOf(html.slice(legend, end));
    assert.equal(/inclusion threshold/.test(words), report.groups.length > 0, name);
    if (report.byImportance) {
      withImportance++;
      assert.ok(words.includes(`share of votes that said important; the line is the whole conversation, ${pct(report.importance)}`), `${name}: the importance key is in the legend`);
      assert.equal(html.split("share of votes that said important").length, 2, `${name}: and nowhere else in the table`);
    }
  }
  assert.ok(withImportance > 0);
});

test("the topics table: beside each row, not inside the button that opens and closes it, the texts the topic has and a solid button for each it can have generated, with its tokens", () => {
  const counts = { narrative: 0, statement: 0, label: 0 };
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const page = overviewPage(report, links);
    absent(textOf(overviewPage(readDocument(ownWords(doc)), links)), /Anthropic|\bcost/i, name);
    for (const t of report.topics) {
      const at = page.indexOf(`id="t-${t.id}"`);
      const toggle = page.slice(page.indexOf('<button type="button" class="sr-h"', at), page.indexOf("</button></h3>", at));
      absent(toggle, /class="c-l"|class="gen"|Generate/, `${name} ${t.id}: nothing of it in the row's button`);
      const start = page.indexOf("</button></h3>", at) + "</button></h3>".length;
      const cell = page.slice(start, page.indexOf('<div class="sr-b">', at));
      const button = (kind, words, e) => `<button type="button" class="gen" data-generate="${kind}">${words}<span class="tk"><span>${e.in.toLocaleString("en-US")} tokens in</span><span>${e.out.toLocaleString("en-US")} tokens out</span></span></button>`;
      const narrative = t.narrative ? "<b>Narrative report</b>" : button("narrative", "Generate narrative report", t.gen.narrative);
      const statement = t.statement ? '<b><i class="sw round s-agree"></i>Collective statement</b>' : t.included.length >= report.rule.statement_least ? button("statement", "Generate collective statement", t.gen.statement) : "";
      assert.equal(cell, `<div class="c-l">${narrative}${statement}</div>`, `${name} ${t.id}`);
      if (!t.narrative) counts.narrative++;
      if (!t.statement && t.gen.statement) counts.statement++;
      if (t.narrative || t.statement) counts.label++;
    }
  }
  assert.ok(counts.narrative > 0 && counts.statement > 0 && counts.label > 0);
});

test("against the Topics heading: a button to generate every narrative report, and one for every collective statement, each where at least one topic would get one, with the totals of their tokens; no other solid button on any page", () => {
  let both = 0;
  let one = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const page = overviewPage(report, links);
    const table = page.slice(page.indexOf('id="table"'));
    const all = (kind, words, e) => (e ? `<button type="button" class="gen" data-generate="${kind}">${words}<span class="tk"><span>${e.in.toLocaleString("en-US")} tokens in</span><span>${e.out.toLocaleString("en-US")} tokens out</span></span></button>` : "");
    const buttons = all("narratives", "Generate all narrative reports", report.generate.narrative) + all("statements", "Generate all collective statements", report.generate.statement);
    assert.ok(table.startsWith(`id="table"><div class="tt"><h2>Topics</h2>${buttons ? `<div class="gen-all">${buttons}</div>` : ""}</div>`), name);
    const sum = (kind) => report.topics.reduce((a, t) => a + (t.gen[kind] ? t.gen[kind].in : 0), 0);
    if (report.generate.narrative) assert.equal(report.generate.narrative.in, sum("narrative"), name);
    if (report.generate.statement) assert.equal(report.generate.statement.in, sum("statement"), name);
    assert.equal(!!report.generate.narrative, report.topics.some((t) => !t.narrative), name);
    assert.equal(!!report.generate.statement, report.topics.some((t) => t.gen.statement), name);
    if (report.generate.narrative && report.generate.statement) both++;
    else if (report.generate.narrative || report.generate.statement) one++;
    // The solid buttons are these and those of the topics, and nothing else on any page.
    const gens = allPages(report).split('class="gen"').length - 1;
    const rows = report.topics.reduce((a, t) => a + (t.gen.narrative ? 1 : 0) + (t.gen.statement ? 1 : 0), 0);
    assert.equal(gens, rows + buttons.split('class="gen"').length - 1, name);
  }
  assert.ok(both > 0 && one > 0);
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

test("a statement card, on the report and on its own page: the line, the chart and its legend under the statement are closed at first, under one control", () => {
  let cards = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const pages = [...(report.statements.length ? [statementsPage(report, links)] : []), ...report.statements.map((t) => statementPage(report, links, t))];
    for (const html of pages) {
      for (const [, card] of html.matchAll(/<div class="card">([\s\S]*?)<footer>/g)) {
        cards++;
        const from = card.slice(card.indexOf('<div class="from">'));
        assert.ok(from.startsWith(`<div class="from"><details class="fold"><summary>${FOLD}</summary><p class="f">`), `${name}: closed, its control first`);
        absent(from, /<details class="fold" open/, name);
        assert.equal(from.split("<summary>").length, 2, `${name}: one control`);
        const inside = from.slice(0, from.lastIndexOf("</details>"));
        if (report.groups.length) assert.ok(inside.includes('<div class="swarm" data-swarm=') && inside.includes('<ul class="lg">'), `${name}: the chart and its legend are inside`);
        absent(card.slice(0, card.indexOf('<div class="from">')), /class="swarm"|class="f"/, name);
      }
    }
  }
  assert.ok(cards > 2, String(cards));
});

test("a statement card's footer: on the page of the statements only how it was made; on the statement's own page, the whole footer", () => {
  let checked = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const footers = (html) => [...html.matchAll(/<footer>([\s\S]*?)<\/footer>/g)].map((m) => m[1]);
    for (const f of report.statements.length ? footers(statementsPage(report, links)) : []) {
      checked++;
      assert.match(f, /^<p class="cv end"><a class="by" href="[^"]+">[^<]+<\/a><\/p>$/, name);
      absent(f, /run on|polis\.example|people,/, name);
      assert.ok(!textOf(f).includes(esc(report.title)), `${name}: no title`);
    }
    for (const t of report.statements) {
      const [f] = footers(statementPage(report, links, t));
      assert.ok(f.startsWith('<p class="cv"><b>Polis</b> run on polis.example</p>'), name);
      assert.ok(f.includes(`<p class="cv">${esc(report.title)}</p>`), name);
      assert.match(f, /<p class="cv end"><span>[\d,]+ people[^<]*<\/span><a class="by" href="[^"]+">[^<]+<\/a><\/p>$/, name);
    }
  }
  assert.ok(checked >= 2, String(checked));
});

test("how the groups differ starts with the key, and each group card's name marks its own row", () => {
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = overviewPage(report, links);
    if (report.groups.length < 2) {
      absent(html, /class="key1"|class="own-at"/, name);
      continue;
    }
    const n = report.groups.length;
    const c = report.comments.slice().sort((a, b) => b.important - a.important || b.voters - a.voters)[0];
    const differ = html.slice(html.indexOf('id="differ"'), html.indexOf("</section>", html.indexOf('id="differ"')));
    // The key: right after the heading, the comment important to the most people, its mini graphic with each group's letter joined to its row.
    assert.ok(differ.startsWith(`id="differ"><h2>How the ${spelled(n)} groups differ</h2><figure class="key1"><div class="call" data-key="${c.id}">`), name);
    const key = differ.slice(differ.indexOf('<figure class="key1">'), differ.indexOf("</figure>") + 9);
    assert.equal(key, `<figure class="key1"><div class="call" data-key="${c.id}">${callout(report, c, "rows")}</div></figure>`, name);
    assert.equal(key.split("<text ").length - 1, n, `${name}: each letter once`);
    assert.equal(key.split('class="ldr"').length - 1, c.g.filter((v) => v[0] + v[1]).length, `${name}: a line to each row drawn`);
    assert.ok(key.includes('<svg x="70" y="') && key.includes('class="mg mg-rows"'), name);
    assert.equal(textOf(key).trim(), "", `${name}: no caption, no words`);
    absent(key, /figcaption/, name);
    // Each card's name: the mini graphic's outline, its own row dark.
    const heads = [...differ.matchAll(/<article class="card gc"><header><h3>([\s\S]*?)<\/h3>/g)].map((m) => m[1]);
    if (report.difference && report.difference.groups.some((g) => g.sentences.length)) assert.equal(heads.length, n, name);
    heads.forEach((h, i) => {
      assert.equal(h, `Group ${esc(report.groups[i].label)} <span class="own-at" data-own="${i}">${ownMark(report, i, "rows")}</span>`, name);
      assert.equal(h.split('class="own"').length - 1, 1, name);
      assert.equal(h.split('class="oth"').length - 1, n - 1, name);
    });
    // Both follow the drawing chosen; Pile has no row of its own for a group.
    for (const kind of ["rows", "lanes", "pile"]) assert.ok(callout(report, c, kind).includes(`class="mg mg-${kind}"`), `${name} ${kind}`);
    assert.equal(ownMark(report, 0, "pile"), "");
    assert.match(ownMark(report, 0, "lanes"), /^<svg class="mg own-mark" width="34" height="14"/);
  }
});

test("the dots' legend says nothing of importance or size; the table's legend uses a statement card's words and marks, and its chart's", () => {
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = allPages(report);
    absent(html, /important to more of its voters|larger, important/, name);
    absent(html.replace(/<p class="key">[\s\S]*?<\/p>/g, ""), /class="sz"/, `${name}: the size circles are in the plot's key only`);
    if (!report.groups.length) continue;
    const page = overviewPage(report, links);
    const table = page.slice(page.indexOf('id="table"'), page.indexOf('id="made"'));
    const legend = table.slice(table.indexOf('<ul class="lg ls">'), table.indexOf("</ul>", table.indexOf('<ul class="lg ls">')));
    assert.ok(legend.includes(dotKinds(report, report.topics)), `${name}: the kinds of dot, by a card's legend's own code`);
    const words = textOf(legend);
    for (const w of ["inclusion threshold", `← ${report.say.disagree}`, `${report.say.agree} →`]) assert.ok(words.includes(w), `${name}: ${w}`);
    absent(words, /Each dot|Dashed|enough to include|not enough consensus to include|enough consensus to include:/, name);
    assert.ok(legend.includes('class="th2"'), `${name}: the threshold drawn as on the chart`);
    for (const t of report.statements) {
      const card = dotsLegend(report, t);
      for (const [, item] of card.matchAll(/<li>(?:<svg[\s\S]*?<\/svg>)?([^<]+)<\/li>/g)) assert.ok(words.includes(item), `${name}: the card's "${item}" is in the table's legend`);
    }
  }
});

test("the plot of the topics stands right under the Topics heading, before its legend, its orders and the column names, with his title; its key has three circles of different sizes and no words on size or on the dotted lines", () => {
  let plots = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const page = overviewPage(report, links);
    if (!hasScatter(report)) {
      absent(page, /data-scatter/, name);
      continue;
    }
    plots++;
    assert.equal(page.split("data-scatter").length, 2, `${name}: one plot`);
    const table = page.slice(page.indexOf('id="table"'), page.indexOf('id="made"'));
    const fig = table.indexOf('<figure class="plate fig wide">');
    assert.ok(table.replace(/^id="table"><div class="tt"><h2>Topics<\/h2>(<div class="gen-all">.*?<\/button><\/div>)?<\/div>/, 'id="table"><h2>Topics</h2>').startsWith('id="table"><h2>Topics</h2><figure class="plate fig wide"><figcaption>Topics by importance and group-informed consensus</figcaption>'), `${name}: right after the heading, with its title`);
    absent(page, /Importance and group-informed consensus, by topic/, name);
    const bar = table.indexOf('<div class="bar2">');
    assert.ok(table.indexOf("</figure>", fig) < bar, `${name}: before the legend and the orders`);
    assert.ok(bar < table.indexOf('<div class="th"'), `${name}: and they before the column names`);
    const key = table.slice(table.indexOf('<p class="key">', fig), table.indexOf("</p>", table.indexOf('<p class="key">', fig)));
    assert.ok(key.includes(SIZES), `${name}: the three circles`);
    assert.equal(key.split('class="sz"').length - 1, 3, name);
    absent(textOf(key), /larger circle|more comments|dotted lines|whole conversation/, name);
    assert.equal(textOf(key).includes("Bold: has a narrative report."), report.narratives.length > 0, name);
  }
  assert.ok(plots > 0);
});

test("the contents: How was this generated? alone opens in a new tab, with a drawn arrow out and no words beside it", () => {
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = overviewPage(report, links);
    const nav = html.slice(html.indexOf('<nav class="toc" id="contents"'), html.indexOf("</nav>") + 6);
    const how = /<li><a href="([^"]*)" target="_blank" rel="noopener">How was this generated\?(<svg class="out"[\s\S]*?<\/svg>)<\/a><\/li>/.exec(nav);
    assert.ok(how, name);
    assert.equal(how[1], links.how, name);
    assert.match(how[2], /aria-hidden="true"/, name);
    assert.equal(textOf(how[2]).trim(), "", name);
    assert.equal(nav.split('target="_blank"').length - 1, 1, `${name}: only that entry`);
  }
});

test("the contents list the topics in the order the table stands in at first", () => {
  let checked = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = overviewPage(report, links);
    const nav = html.slice(html.indexOf('<nav class="toc" id="contents"'), html.indexOf("</nav>") + 6);
    const [, first] = topicOrders(report)[0];
    const order = firstOrder(report);
    if (report.byImportance) assert.equal(first, "Most important", name);
    const listed = (prefix) => [...nav.matchAll(new RegExp(`<a href="#${prefix}([^"]+)">`, "g"))].map((m) => m[1]);
    const sorted = (topics) => topics.slice().sort(order).map((t) => t.id);
    const narr = nav.indexOf("Narrative reports");
    if (narr >= 0) assert.deepEqual([...nav.slice(narr, nav.indexOf("</ul>", narr)).matchAll(/<a href="#t-([^"]+)">/g)].map((m) => m[1]), sorted(report.narratives), `${name}: narrative reports`);
    const at = nav.indexOf('<a href="#table">');
    const every = nav.slice(at, nav.indexOf("</ul>", at));
    assert.deepEqual([...every.matchAll(/<a href="#t-([^"]+)">/g)].map((m) => m[1]), sorted(report.topics), `${name}: every topic`);
    const st = nav.indexOf("Collective statements");
    if (st >= 0) assert.deepEqual([...nav.slice(st, nav.indexOf("</ul>", st)).matchAll(/<a href="#t-([^"]+)">/g)].map((m) => m[1]), sorted(report.statements), `${name}: collective statements`);
    assert.deepEqual(listed("s-"), [], name);
    checked += report.byImportance ? 1 : 0;
  }
  assert.ok(checked >= 1, String(checked));
});

test("how the groups differ: no line under the heading of the comments most representative of the groups", () => {
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    const html = overviewPage(report, links);
    absent(html, /<p class="sub">|chooses them|most unlike everyone else|on every group’s list/, name);
    const at = html.indexOf("<figcaption>The comments most representative of the groups</figcaption>");
    if (at >= 0) assert.ok(html.startsWith('<div class="ladder', at + "<figcaption>The comments most representative of the groups</figcaption>".length), name);
  }
});

test("the votes legend's marks: Rows' colours on the page as drawn; in Lanes and Pile, that drawing of a comment all agreed with and one all disagreed with", () => {
  const report = readDocument(fixture("three-groups.report"));
  assert.equal(voteMark(report, "a", "rows"), '<i class="sw a" data-vote="a"></i>');
  assert.equal(voteMark(report, "d", "rows"), '<i class="sw d" data-vote="d"></i>');
  assert.ok(overviewPage(report, links).includes('<ul class="lg vt"><li><i class="sw a" data-vote="a"></i>% agree</li><li><i class="sw d" data-vote="d"></i>% disagree</li></ul>'));
  for (const kind of ["lanes", "pile"]) {
    const a = voteMark(report, "a", kind);
    const d = voteMark(report, "d", kind);
    assert.match(a, new RegExp(`^<span class="vm" data-vote="a"><svg class="mg mg-${kind}" width="34" height="14"`), kind);
    assert.match(d, new RegExp(`^<span class="vm" data-vote="d"><svg class="mg mg-${kind}" width="34" height="14"`), kind);
    // The agree mark stands at the right end, the disagree mark at the left.
    const x = (m) => Number(/<rect class="ink" x="([\d.]+)"/.exec(m)[1]);
    assert.ok(x(a) > 25 && x(d) < 5, `${kind}: ${x(a)} ${x(d)}`);
    assert.equal(textOf(a + d).trim(), "", kind);
  }
});

test('the topics part shows ten topics at first and, under them, one "Next 10" where there are more', () => {
  assert.equal(TOPICS_AT_A_TIME, 10);
  const NEXT = '<div class="seg topics-next"><button type="button" data-more>Next 10</button></div>';
  const big = overviewPage(readDocument(fixture("biodiversity.report")), links);
  assert.equal(big.split(NEXT).length, 2, "one control");
  const table = big.slice(big.indexOf('id="table"'), big.indexOf('id="made"'));
  assert.ok(table.indexOf(NEXT) > table.lastIndexOf('<section class="sr'), "under the topics");
  assert.equal(table.split('<section class="sr').length - 1, 13, "every topic has its row");
  assert.equal(table.split(/<section class="sr[^"]*" hidden /).length - 1, 3, "three hidden");
  const small = overviewPage(readDocument(fixture("three-groups.report")), links);
  absent(small, /data-more|class="seg topics-next"/, "four topics: no control");
});

test("a report of 500 topics: ten drawn, the rest hidden with no body, one control; the contents list every topic, ten shown", (t) => {
  const report = readDocument(repeated(fixture("biodiversity.report"), 500));
  assert.equal(report.topics.length, 500);
  const start = performance.now();
  const page = overviewPage(report, links);
  const ms = performance.now() - start;
  t.diagnostic(`the overview of 500 topics written in ${ms.toFixed(0)} ms, ${page.length} characters`);
  assert.equal(page.split('<section class="sr').length - 1, 500);
  assert.equal(page.split(/<section class="sr[^"]*" hidden /).length - 1, 490);
  assert.equal(page.split('<div class="sr-b"></div></section>').length - 1, 490);
  assert.equal(page.split("data-more>Next 10</button>").length, 2);
  const nav = page.slice(page.indexOf('<nav class="toc"'), page.indexOf("</nav>"));
  assert.equal(nav.split('<a href="#t-').length - 1, 500, "every topic listed");
  assert.equal(nav.split('<li hidden><a href="#t-').length - 1, 490, "ten shown");
  assert.equal(nav.split("data-toc-more>Show 10 more</button><button type=\"button\" data-toc-all>Show all</button>").length, 2);
});

test("the plot of 500 topics has every topic, each going to its row", (t) => {
  const report = readDocument(repeated(fixture("three-groups.report"), 500));
  assert.ok(hasScatter(report));
  const places = new Map(report.topics.map((x) => [x.id, x.place]));
  const measure = (words, size) => words.length * size * 0.55;
  for (const W of [1100, 358]) {
    const start = performance.now();
    const svg = scatter(report, W, places, measure);
    t.diagnostic(`the plot of 500 topics at ${W} px drawn in ${(performance.now() - start).toFixed(0)} ms`);
    assert.equal(svg.split("<circle data-go=").length - 1, 500);
    for (const x of report.topics) assert.ok(svg.includes(`<circle data-go="${x.id}"`), x.id);
  }
});

test("the page of the collective statements: its own address, every statement as a card, the report linked; the report keeps each statement inside its topic", () => {
  assert.deepEqual(fromAddress("/collective_statements_polis2_beta/2fixture"), { reportId: "2fixture", view: "statements", topic: null });
  assert.deepEqual(fromAddress("/collective_statements_polis2_beta/r2fixture/"), { reportId: "r2fixture", view: "statements", topic: null });
  assert.equal(links.statements, "/collective_statements_polis2_beta/2fixture");
  let checked = 0;
  for (const [name, doc] of documents) {
    const report = readDocument(doc);
    if (!report.statements.length) continue;
    const html = statementsPage(report, links);
    assert.ok(html.includes(`<nav class="crumb"><a href="${links.report}">The report</a></nav>`), name);
    assert.ok(html.includes("<h1>Collective statements</h1>"), name);
    for (const t of report.statements) assert.ok(html.includes(`id="s-${t.id}"`) && html.includes(`<a href="${links.statement(t.id)}">`), `${name}: ${t.id}`);
    assert.equal(html.split('<article class="unit').length - 1, report.statements.length, name);
    // Its crumb on a statement's own page and on how it was generated goes to this page.
    assert.ok(statementPage(report, links, report.statements[0]).includes(`<a href="${links.statements}">All collective statements</a>`), name);
    assert.ok(howPage(report, links).includes(`<a href="${links.statements}">All collective statements</a>`), name);
    checked++;
  }
  assert.ok(checked >= 1);
});

test("the topics stand at first with a collective statement first, then by share of votes said important, then by division; no order is pressed", () => {
  let checked = 0;
  for (const [name, doc] of [...documents, ["three groups, statements added", (() => {
    const two = fixture("three-groups.report");
    const s = two.topics.find((t) => t.statement).statement;
    for (const t of two.topics) if (!t.statement) t.statement = { ...s, topic: t.id };
    return two;
  })()]]) {
    const report = readDocument(doc);
    const topics = firstOrdered(report);
    const important = (t) => (t.importance === null ? -1 : t.importance);
    const divided = (t) => t.divided / t.comments.length;
    for (let i = 1; i < topics.length; i++) {
      const [a, b] = [topics[i - 1], topics[i]];
      const key = (t) => [Number(!!t.statement), report.byImportance ? important(t) : 0, report.groups.length > 1 ? divided(t) : 0, -t.place];
      const [ka, kb] = [key(a), key(b)];
      const at = ka.findIndex((v, j) => v !== kb[j]);
      assert.ok(at >= 0 && ka[at] > kb[at], `${name}: ${a.id} before ${b.id}`);
    }
    const html = overviewPage(report, links);
    if (report.topics.length) {
      absent(html, /data-sort="[a-z]+" aria-pressed="true"/, `${name}: no order pressed`);
      assert.match(html, /<select data-sort-select><option value="" selected disabled hidden><\/option>/, name);
      const rows = [...html.matchAll(/<section class="sr[^"]*"(?: hidden)? id="t-([^"]+)"/g)].map((m) => m[1]);
      assert.deepEqual(rows, topics.map((t) => t.id), `${name}: the rows in that order`);
    }
    if (report.statements.length && report.statements.length < report.topics.length) assert.ok(topics[0].statement, name);
    checked++;
  }
  assert.ok(checked >= 4);
});

test("how it was generated: each step a model wrote links to the file that wrote it, by the path alone, when its instructions are known", () => {
  const [sha, file] = Object.entries(PROMPT_FILES)[0];
  assert.match(file.commit, /^[0-9a-f]{40}$/);
  const made = (s) => ({ made: { instructions: { version: "v", sha256: s } } });
  const link = promptLinks([made(sha), made(sha)]);
  assert.equal(link, `<a href="https://github.com/compdemocracy/polis/blob/${file.commit}/${file.path}#${file.lines}">${file.path}</a>`);
  assert.equal(promptLinks([made(sha), made("0".repeat(64))]), "", "a step with a text not traced links nothing");
  assert.equal(promptLinks([]), "");
  // A report whose texts carry those instructions: the three steps the model wrote each have the link.
  const doc = fixture("three-groups.report");
  const known = JSON.parse(JSON.stringify(doc).replace(/"sha256":"[0-9a-f]{64}"(?=\})/g, `"sha256":"${sha}"`));
  const report = readDocument(known);
  const how = howPage(report, links);
  const linked = how.split(`>${file.path}</a>`).length - 1;
  assert.equal(linked, [report.difference, report.narratives.length, report.statements.length].filter(Boolean).length, how.slice(0, 200));
  absent(howPage(readDocument(doc), links), /github\.com/, "made-up instructions are linked to nothing");
});

test("the wall of statements: each card goes to the column shorter so far, the left when even; in order on a phone", () => {
  const doc = fixture("three-groups.report");
  const s = doc.topics.find((t) => t.statement).statement;
  const words = (n) => [{ clauses: [{ text: "w".repeat(n), citations: s.sentences[0].clauses[0].citations }] }];
  const ids = doc.topics.slice(0, 3).map((t) => t.id);
  doc.topics.slice(0, 3).forEach((t, i) => (t.statement = { ...s, topic: t.id, sentences: words([500, 50, 50][i]) }));
  const report = readDocument(doc);
  const html = statementsPage(report, links);
  const cols = html.slice(html.indexOf('<div class="cols">'));
  const right = cols.indexOf("</div></article></div><div>") ;
  assert.ok(right > 0);
  const inLeft = (id) => cols.indexOf(`id="s-${id}"`) < right;
  const order = report.statements.map((t) => t.id);
  assert.deepEqual(order.map(inLeft), [true, false, false], order.join(","));
  report.statements.forEach((t, i) => assert.ok(html.includes(`id="s-${t.id}" style="order:${i}"`), t.id));
  assert.ok(ids.length === 3);
});
