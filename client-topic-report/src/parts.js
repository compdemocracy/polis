/* The parts the three pages share: sentences with the votes they rest on, the
   legends, and a collective statement as a card. */
import { dotMark, pictureButton, voteMark } from "./marks.js";
import { finding, method } from "./report.js";
import { esc, num, smart } from "./words.js";

/* A sentence, each clause followed by the votes of the comments it rests on, a
   comment's picture once in a paragraph (`shown`). A space stands before every
   clause that does not begin with a punctuation mark. */
export function sentence(report, s, shown = new Set()) {
  let out = "";
  s.clauses.forEach((clause, i) => {
    let text = smart(clause.text.trim());
    let mark = "";
    const end = /^([\s\S]*?)([,.;:!?])$/.exec(text);
    if (end) [, text, mark] = end;
    const ids = clause.citations.filter((id) => !shown.has(id) && report.byId.has(id));
    ids.forEach((id) => shown.add(id));
    if (i && !/^[,.;:!?)]/.test(text || mark)) out += " ";
    if (!ids.length) {
      out += esc(text) + mark;
      return;
    }
    // The last word, its picture and the mark after it stay on one line.
    const cut = text.lastIndexOf(" ") + 1;
    const buttons = ids.map((id) => pictureButton(report, report.byId.get(id)));
    const only = buttons.length === 1;
    out += esc(text.slice(0, cut)) + `<span class="nb">${esc(text.slice(cut))}${buttons[0]}${only ? mark : ""}</span>`;
    if (!only) out += buttons.slice(1, -1).join("") + `<span class="nb">${buttons[buttons.length - 1]}${mark}</span>`;
  });
  return out;
}
export const words = (report, sentences) => `<div class="words">${sentences.map((s) => `<p>${sentence(report, s)}</p>`).join("")}</div>`;

/* ---- legends: each shows the marks themselves, and only those that are there ---- */
/* Its marks are drawn in Rows; the chooser redraws them in the drawing chosen. */
export const votesLegend = (after = "") => `<ul class="lg vt"><li>${voteMark(null, "a", "rows")}% agree</li><li>${voteMark(null, "d", "rows")}% disagree</li>${after}</ul>`;

/* Three circles of different sizes: the key to the size of the topics plot's circles. */
export const SIZES = '<svg class="pm" width="38" height="17" viewBox="0 0 38 17" aria-hidden="true"><circle class="sz" cx="4" cy="8.5" r="2.6"/><circle class="sz" cx="14" cy="8.5" r="4.6"/><circle class="sz" cx="29" cy="8.5" r="7.6"/></svg>';
export const rejectedWords = (report, comments) => (comments.every((c) => c.sameSide || report.groups.length === 1) ? report.say.disagree : "enough consensus on disagreeing");
/* The kinds of dot on the charts of some topics, each with its mark: one topic's
   (a statement card's chart, a topic's own chart), or every topic's (the table's
   mini charts). */
export function dotKinds(report, topics) {
  const li = (mark, text) => `<li>${mark}${text}</li>`;
  const has = (kind) => topics.some((t) => t.comments.some((c) => c.kind === kind));
  const rejected = topics.flatMap((t) => t.included.filter((c) => c.kind === "no"));
  let s = "";
  if (topics.some((t) => t.cites.length)) s += li(dotMark("yes", true), "in the collective statement");
  if (topics.some((t) => t.included.some((c) => c.kind === "yes" && !t.cites.includes(c.id)))) s += li(dotMark("yes"), topics.some((t) => t.statement) ? "enough consensus, not in it" : "enough consensus to include");
  if (rejected.length) s += li(dotMark("no", topics.some((t) => t.included.some((c) => c.kind === "no" && t.cites.includes(c.id)))), rejectedWords(report, rejected));
  if (has("not")) s += li(dotMark("not"), "not enough consensus");
  if (has("few")) s += li(dotMark("few"), "too few votes");
  return s;
}
export const dotsLegend = (report, t) => `<ul class="lg">${dotKinds(report, [t])}</ul>`;

export const swarmBox = (report, t, numbered = false) => (report.groups.length ? `<div class="swarm" data-swarm="${t.id}"${numbered ? " data-numbered" : ""}></div>${dotsLegend(report, t)}` : "");

/* Under a statement: how many of the topic's comments had enough consensus, its
   chart and the chart's legend, closed at first under one control. */
export const FOLD = "The comments on this topic";

export const statementKind = (tag) => `<${tag} class="kind"><i class="sw round s-agree"></i>Collective statement</${tag}>`;
export const methodLink = (report, links) => `<a class="by" href="${links.how}">${esc(method(report))}</a>`;

const chars = (t) => t.statement.sentences.reduce((n, s) => n + s.clauses.reduce((m, c) => m + c.text.length, 0), 0);
const long = (t) => chars(t) > 620;

/* One statement, whole: what it is about, what it says with the votes under every
   clause, and, closed at first, the comments it comes out of with their legend. Its
   footer on the report is how it was made; on its own page (`alone`), which is shared,
   also where Polis ran, the conversation, and its people and dates. */
export function card(report, links, t, { alone = false, order = 0 } = {}) {
  const title = alone ? `<h1>${esc(t.name)}</h1>` : `<h3><a href="${links.statement(t.id)}">${esc(t.name)}</a></h3>`;
  const people = `${num(report.people)} people${report.dates ? ", " + report.dates : ""}`;
  return (
    `<article class="unit${long(t) ? " big" : ""}" id="s-${t.id}" style="order:${order}"><div class="card">` +
    `<header><button type="button" class="share" data-share="${t.id}">Share</button>${statementKind("p")}${title}</header>` +
    `<div class="say">${words(report, t.statement.sentences)}${votesLegend()}</div>` +
    `<div class="from"><details class="fold"><summary>${FOLD}</summary><p class="f">${finding(report, t)}.</p>${swarmBox(report, t)}</details></div>` +
    `<footer>${alone ? `<p class="cv"><b>Polis</b> run on ${esc(links.host)}</p><p class="cv">${esc(report.title)}</p><p class="cv end"><span>${people}</span>${methodLink(report, links)}</p>` : `<p class="cv end">${methodLink(report, links)}</p>`}</footer>` +
    "</div></article>"
  );
}

/* Cards in two columns that fill on their own, a wall: each card in turn goes to the
   column that is shorter so far (by the length of its statement, and what every card
   has besides), the left one when they are even; one with a long statement across
   both. On a phone the columns are one, in the order given. */
const BESIDES = 300;
export function cards(report, links, topics) {
  const runs = [];
  topics.forEach((t, order) => {
    const html = card(report, links, t, { order });
    if (long(t)) runs.push(html);
    else if (Array.isArray(runs[runs.length - 1])) runs[runs.length - 1].push([html, t]);
    else runs.push([[html, t]]);
  });
  const wall = (run) => {
    const sides = [[], []];
    const heights = [0, 0];
    run.forEach(([html, t]) => {
      const side = heights[1] < heights[0] ? 1 : 0;
      sides[side].push(html);
      heights[side] += BESIDES + chars(t);
    });
    return sides.map((side) => `<div>${side.join("")}</div>`).join("");
  };
  return runs.map((run) => (Array.isArray(run) ? `<div class="cols">${wall(run)}</div>` : run)).join("");
}
