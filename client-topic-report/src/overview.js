/* /report_polis2_beta/<report id>: a table of contents, how the groups differ,
   and the topics, with the plot of them by importance and consensus, every one
   open, each with its collective statement inside it. Beside a topic's row, not
   part of what opens and closes it, a button for each text it can have generated
   with the tokens it would take (tokens.js); against the heading, the buttons for
   all of them. The collective statements as cards, all together, are a page of
   their own (statements.js). */
import { freshnessNotice } from "./freshness.js";
import { hasScatter } from "./charts.js";
import { DRAWINGS, commentRows, picture } from "./marks.js";
import { groupsSection } from "./groups.js";
import { finding } from "./report.js";
import { SIZES, cards, dotKinds, methodLink, sentence, statementKind, swarmBox } from "./parts.js";
import { esc, list, num, pct, plural, spelled } from "./words.js";

const pressed = (on) => `aria-pressed="${on ? "true" : "false"}"`;

/* The comment important to the most people; where nobody could say, the one most people voted on. */
const example = (report) => report.comments.slice().sort((a, b) => b.important - a.important || b.voters - a.voters)[0];

/* The choice of drawing for every group voting mini graphic on the page; it stands after how the groups differ. */
function drawingChooser(report) {
  if (!report.groups.length) return "";
  const c = example(report);
  const drawings = DRAWINGS.map(([key, name]) => `<button type="button" data-drawing="${key}" ${pressed(key === "rows")} aria-label="${name}">${c ? picture(report, c, key) : ""}<span>${name}</span></button>`).join("");
  return `<div class="mgc" role="group" aria-label="Group voting mini graphic"><p class="label">Group voting mini graphic</p><div class="seg mgs">${drawings}</div></div>`;
}

function header(report) {
  const options =
    '<div class="opts" role="group" aria-label="Colours"><div><p class="label">Colours</p><div class="seg">' +
    `<button type="button" data-colours="standard" ${pressed(true)}>Standard</button><button type="button" data-colours="cvd" ${pressed(false)}>Colour-blind</button></div></div>` +
    "</div>";
  const fact = (value, words, cls = "") => `<li><b${cls}>${value}</b><span>${words}</span></li>`;
  const counted = (n, word) => fact(num(n), word + (n === 1 ? "" : "s"));
  const sizes = report.groups.map((g, i) => `${esc(g.label)}, ${num(g.members)}${i ? "" : " people"}`).join("; ");
  const facts = [
    fact(num(report.people), report.people === 1 ? "person voted" : "people voted"),
    counted(report.comments.length, "comment"),
    counted(report.votes, "vote"),
    report.groups.length ? fact(num(report.groups.length), `opinion group${report.groups.length === 1 ? "" : "s"}: ${sizes}`) : "",
    counted(report.topics.length, "topic"),
    report.byImportance ? fact(pct(report.importance), "of votes said important", ' class="imp"') : "",
  ].join("");
  return `<header class="top" id="top"><div class="hd"><div>${report.dates ? `<p class="label">${report.dates}</p>` : ""}<h1>${esc(report.title)}</h1></div><div class="side">${options}</div></div><ul class="facts six">${facts}</ul></header>`;
}

/* ---- the plot, in the topics part right under its heading, above its legend and its orders ---- */
function plot(report) {
  if (!hasScatter(report)) return "";
  const any = (f) => report.topics.some(f);
  const key = (cls, text) => `<span><i class="sw ${cls} round"></i>${text}</span>`;
  return (
    '<figure class="plate fig wide"><figcaption>Topics by importance and group-informed consensus</figcaption><div class="scatter" data-scatter></div><p class="key">' +
    (any((t) => t.statement) ? key("s-agree", "a collective statement") : "") +
    (any((t) => !t.statement && t.included.length) ? key("s-some", `comments with enough consensus to include${any((t) => t.statement) ? ", no statement" : ""}`) : "") +
    (any((t) => !t.included.length) ? key("s-hollow", "no comment with enough") : "") +
    `<span>${report.narratives.length ? "<b>Bold:</b> has a narrative report. " : ""}${SIZES}</span><span class="only-s">The numbers are the topics’ places in the list below.</span></p></figure>`
  );
}

/* ---- a topic, opened ---- */
const topicLink = (t) => `<a href="#t-${t.id}">${esc(t.name)}</a>`;
function place(t) {
  const b = [];
  if (t.inside) b.push(`Part of ${topicLink(t.inside)}.`);
  if (t.holds.length) b.push(`Takes in ${list(t.holds.map(topicLink))}.`);
  if (t.also.length) b.push(`The map also calls it “${list(t.also.map(esc))}”.`);
  return b.length ? `<p class="place">${b.join(" ")}</p>` : "";
}
const lead = (report, t) => (t.narrative.lead ? `<p class="lead">${sentence(report, t.narrative.lead)}</p>` : "");
const prose = (report, t) =>
  `<div class="prose">${t.narrative.paragraphs
    .map((p) => {
      const shown = new Set();
      return `<h5>${esc(p.title)}</h5><p>${p.sentences.map((s) => sentence(report, s, shown)).join(" ")}</p>`;
    })
    .join("")}</div>`;
const every = (t, inTopic) => `<details class="every" data-every="${t.id}"><summary>Every comment ${inTopic}(${t.comments.length})</summary><div></div></details>`;

function figure(report, t) {
  return `<figure class="plate fig"><figcaption>${finding(report, t)}</figcaption>${t.chart ? swarmBox(report, t, true) : ""}${commentRows(report, t.examples, t.chart)}</figure>`;
}

/* What a row of the table opens to: the collective statement first, then the narrative report. */
export function topicBody(report, links, t) {
  const statement = t.statement ? `<section class="statement">${statementKind("h4")}<div>${t.statement.sentences.map((s) => `<p>${sentence(report, s)}</p>`).join("")}</div><p class="note">${methodLink(report, links)}</p></section>` : "";
  const narrative = t.narrative ? `<h4 class="kind">Narrative report</h4>${lead(report, t)}${place(t)}${prose(report, t)}` : place(t);
  return `<div class="in">${statement}${narrative}${figure(report, t)}${t.chart ? every(t, "in this topic ") : ""}</div>`;
}

/* Every comment of a topic, in one of a few orders. */
/* What is not known counts as least; of equals the comment more people voted on is first. */
const known = (v) => (v === null ? 0 : v);
export const COMMENT_ORDERS = {
  important: ["Most important", (a, b) => known(b.steady) - known(a.steady) || b.voters - a.voters],
  agreed: ["Most agreed", (a, b) => known(b.consensus) - known(a.consensus) || b.voters - a.voters],
  voted: ["Most votes", (a, b) => b.voters - a.voters],
  divided: ["Most divided", (a, b) => (b.stand === "opposed") - (a.stand === "opposed") || known(b.distance) - known(a.distance)],
};
/* Those that mean something here: by consensus takes a group, by division two. */
export function commentOrders(report) {
  const n = report.groups.length;
  return [report.byImportance && "important", n > 0 ? "agreed" : "voted", n > 1 && "divided"].filter(Boolean);
}
export function everyComment(report, t, order, button) {
  const orders = commentOrders(report).map((k) => `<button type="button" data-comments="${k}" ${pressed(k === order)}>${COMMENT_ORDERS[k][0]}</button>`);
  const items = t.comments
    .slice()
    .sort(COMMENT_ORDERS[order][1])
    .map((c) => `<li><span>${esc(c.text)}</span>${button(c)}<span class="imp">${report.byImportance && c.important ? `${num(c.important)} of ${num(c.voters)}` : ""}</span></li>`);
  return `<div class="seg">${orders.join("")}</div><ol>${items.join("")}</ol>`;
}

/* ---- the table ---- */
const shareBar = (report, t) => {
  const most = Math.max(...report.topics.map((o) => o.importance || 0)) || 1;
  return `<span class="ibar"><i style="width:${((100 * (t.importance || 0)) / most).toFixed(1)}%"></i><u style="left:${Math.min(100, (100 * report.importance) / most).toFixed(1)}%"></u></span>`;
};

/* The topics part shows this many topics at first, in the order chosen, and this many more at each "Next". */
export const TOPICS_AT_A_TIME = 10;

/* A button that generates a text, with the tokens it would read and write. Pressing it does nothing yet. */
const tokens = (e) => `<span class="tk"><span>${num(e.in)} tokens in</span><span>${num(e.out)} tokens out</span></span>`;
const generate = (kind, words, e) => `<button type="button" class="gen" data-generate="${kind}">${words}${tokens(e)}</button>`;
/* Beside the row: the texts the topic has and, for each it has not, its button where it can be generated. */
function texts(t) {
  const narrative = t.narrative ? "<b>Narrative report</b>" : t.gen.narrative ? generate("narrative", "Generate narrative report", t.gen.narrative) : "";
  const statement = t.statement ? '<b><i class="sw round s-agree"></i>Collective statement</b>' : t.gen.statement ? generate("statement", "Generate collective statement", t.gen.statement) : "";
  return `<div class="c-l">${narrative}${statement}</div>`;
}

/* Every row is open from the start; a reader can close it. A row not shown yet is
   hidden, and its body is drawn when it is shown. */
function row(report, links, t, shown = true) {
  const important = !report.byImportance ? "" : `<span class="c-i"><b class="ml">Important</b>${shareBar(report, t)}<em>${t.importance === null ? "" : pct(t.importance)}</em></span>`;
  const consensus = !report.groups.length ? "" : `<span class="c-g"><b class="ml">Consensus</b><span class="swarm mini" data-swarm="${t.id}" data-mini></span><em>${t.consensus.toFixed(2)}</em></span>`;
  return (
    `<section class="sr${t.narrative ? " full" : ""} open"${shown ? "" : " hidden"} id="t-${t.id}" data-topic="${t.id}"><h3><button type="button" class="sr-h" aria-expanded="true">` +
    `<span class="nm">${esc(t.name)}${t.inside ? `<small>in ${esc(t.inside.name)}</small>` : ""}</span>` +
    `<span class="c-n">${plural(t.comments.length, "comment")}<small>${plural(t.votes, "vote")}</small><small>average ${num(Math.round(t.votes / t.comments.length))} per comment</small></span>` +
    `${important}${consensus}</button></h3>${texts(t)}<div class="sr-b">${shown ? topicBody(report, links, t) : ""}</div></section>`
  );
}

/* The order the topics stand in, in the table and in the contents, until a reader
   chooses one of the orders below (none is pressed until then): a topic with a
   collective statement first; then the larger share of votes said important (a
   topic with none known last); then the more divided, as "Most divided" counts it
   (the share of its comments the groups are opposed on); then the document's own
   order. Where nobody could say important that step is left out, and with fewer
   than two groups the division step. */
export function firstOrder(report) {
  const important = (t) => (t.importance === null ? -1 : t.importance);
  const divided = (t) => t.divided / t.comments.length;
  return (a, b) =>
    Number(!!b.statement) - Number(!!a.statement) ||
    (report.byImportance ? important(b) - important(a) : 0) ||
    (report.groups.length > 1 ? divided(b) - divided(a) : 0) ||
    a.place - b.place;
}
export const firstOrdered = (report) => report.topics.slice().sort(firstOrder(report));

/* The orders of the table. The first is the document's own: by importance or,
   where nobody could say important, by consensus for or against (by votes, where
   there is no group). */
export function topicOrders(report) {
  const byPlace = (a, b) => a.place - b.place;
  const by = (f) => (a, b) => f(b) - f(a) || byPlace(a, b);
  const first = report.byImportance ? "Most important" : report.groups.length ? "Most consensus, for or against" : "Most votes";
  const orders = [["place", first, byPlace]];
  if (report.groups.length) orders.push(["consensus", "Most group-informed consensus", by((t) => t.consensus)]);
  if (report.groups.length > 1) orders.push(["divided", "Most divided", by((t) => t.divided / t.comments.length)]);
  orders.push(["comments", "Most comments", by((t) => t.comments.length)], ["votes", "Most votes per comment", by((t) => t.votes / t.comments.length)]);
  return orders;
}

/* The table's legend, under the plot and above the orders: the mini charts in the
   words of a statement card's chart (its threshold and its two ends) and of its
   legend (the kinds of dot, over every topic), then the importance bar. */
const THRESHOLD = '<svg class="pm" width="9" height="17" viewBox="0 0 9 17" aria-hidden="true"><line class="th2" x1="4.5" x2="4.5" y1="1" y2="16"/></svg>';
function tableLegend(report) {
  const li = (mark, text) => `<li>${mark}${text}</li>`;
  const dots = !report.groups.length ? "" : li(THRESHOLD, "inclusion threshold") + li("", `← ${report.say.disagree}`) + li("", `${report.say.agree} →`) + dotKinds(report, report.topics);
  const important = report.byImportance ? li('<i class="sw imp-sw"></i>', `share of votes that said important; the line is the whole conversation, ${pct(report.importance)}`) : "";
  return dots || important ? `<ul class="lg ls">${dots}${important}</ul>` : "";
}

function table(report, links) {
  if (!report.topics.length) return "";
  const sorts = topicOrders(report).map(([key, name]) => `<button type="button" data-sort="${key}" ${pressed(false)}>${name}</button>`).join("");
  const head =
    '<div class="th" aria-hidden="true"><span>Topic</span><span>Comments and votes</span>' +
    (report.byImportance ? '<span class="imp">Important: share of votes</span>' : "") +
    (report.groups.length ? `<span class="cg-h">Group-informed consensus<i><u>← ${report.say.disagree}</u><u>${report.say.agree} →</u></i></span>` : "") +
    "<span></span></div>";
  const without = (report.byImportance ? "" : " noimp") + (report.groups.length ? "" : " nogroups");
  const legend = tableLegend(report);
  const more = report.topics.length > TOPICS_AT_A_TIME ? `<div class="seg topics-next"><button type="button" data-more>Next ${TOPICS_AT_A_TIME}</button></div>` : "";
  const all = [
    report.generate.narrative && generate("narratives", "Generate all narrative reports", report.generate.narrative),
    report.generate.statement && generate("statements", "Generate all collective statements", report.generate.statement),
  ].filter(Boolean);
  const heading = `<div class="tt"><h2>Topics</h2>${all.length ? `<div class="gen-all">${all.join("")}</div>` : ""}</div>`;
  return `<section class="table${without}" id="table">${heading}${plot(report)}<div class="bar2">${legend ? `<div class="tl">${legend}</div>` : ""}<div class="seg sorts" role="group" aria-label="Order">${sorts}</div></div>${head}<div class="trs">${firstOrdered(report).map((t, i) => row(report, links, t, i < TOPICS_AT_A_TIME)).join("")}</div>${more}</section>`;
}

/* The statements as cards, most important topic first; then those that rest on a
   comment all groups disagree with, which is consensus too, under a heading of
   their own. On the page of the collective statements (statements.js), whose own
   heading names them, the first part has no heading. */
export function statementCards(report, links) {
  if (!report.statements.length) return "";
  const rejects = (t) => t.cites.some((id) => report.byId.get(id).kind === "no" && report.byId.get(id).sameSide);
  const second = report.statements.every(rejects) ? [] : report.statements.filter(rejects);
  const first = report.statements.filter((t) => !second.includes(t));
  return (
    `<section id="statements"><div class="units">${cards(report, links, first)}</div></section>` +
    (second.length
      ? `<section id="reject"><h2>When all groups disagree</h2><p>When all groups disagree with a comment, that is consensus too, and it can be in a statement. This conversation has ${spelled(second.length)}.</p><div class="units${second.length === 1 ? " single" : ""}">${cards(report, links, second)}</div></section>`
      : "")
  );
}

/* ---- the contents, at the top: each part of the page that is there ---- */
/* Beside an entry that opens in a new tab: a small arrow out. */
const OUT = '<svg class="out" width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><path d="M3.5 10.5 10 4M5 3.5h5.5V9"/></svg>';
/* Under "Every topic" the contents list this many topics by name at first, in the order the topics stand in at first, and this many more at each "Show 10 more"; "Show all" lists the rest. */
export const CONTENTS_TOPICS_AT_A_TIME = 10;

function contents(report, links, has) {
  const item = (href, words, sub = "") => `<li><a href="${href}">${words}</a>${sub}</li>`;
  const list = (topics, prefix, atFirst = topics.length) =>
    topics.length ? `<ul class="sub">${topics.map((t, i) => `<li${i < atFirst ? "" : " hidden"}><a href="#${prefix}${t.id}">${esc(t.name)}</a></li>`).join("")}</ul>` : "";
  const N = CONTENTS_TOPICS_AT_A_TIME;
  const more = (topics) => (topics.length > N ? `<div class="seg toc-more"><button type="button" data-toc-more>Show ${N} more</button><button type="button" data-toc-all>Show all</button></div>` : "");
  const count = (n) => ` <small>${n}</small>`;
  // In the order the topics stand in; a statement is inside its topic.
  const topics = firstOrdered(report);
  const narratives = topics.filter((t) => t.narrative);
  const statements = topics.filter((t) => t.statement);
  return (
    '<nav class="toc" id="contents" aria-label="Contents"><p class="label">Contents</p><ol>' +
    item("#top", "Overview") +
    `<li><a href="${links.how}" target="_blank" rel="noopener">How was this generated?${OUT}</a></li>` +
    (has.differ ? item("#differ", `How the ${spelled(report.groups.length)} groups differed`) : "") +
    (topics.length ? item("#table", "Every topic" + count(topics.length), list(topics, "t-", N) + more(topics)) : "") +
    (narratives.length ? item(`#t-${narratives[0].id}`, "Narrative reports" + count(narratives.length), list(narratives, "t-")) : "") +
    (statements.length ? item(`#t-${statements[0].id}`, "Collective statements" + count(statements.length), list(statements, "t-")) : "") +
    "</ol></nav>"
  );
}

/* On a phone, once the contents have scrolled away: back to the top, back to the start of the part being read, and the order of the topics (empty until one is chosen). */
function phoneBar(report) {
  const sort = report.topics.length
    ? `<label><span>Sort</span><select data-sort-select><option value="" selected disabled hidden></option>${topicOrders(report)
        .map(([key, name]) => `<option value="${key}">${name}</option>`)
        .join("")}</select></label>`
    : "";
  return `<div class="pbar" hidden><button type="button" data-to="top">↑ Top</button><button type="button" data-to="section">↑ Section</button>${sort}</div>`;
}

export function overviewPage(report, links) {
  const differ = groupsSection(report, example(report));
  const has = { differ: !!differ };
  return (
    `<main class="stats vals">${header(report)}${freshnessNotice(report)}${contents(report, links, has)}${differ}${drawingChooser(report)}` +
    `${table(report, links)}` +
    `<div class="col"><section class="text" id="made"><h2><a href="${links.how}">How was this generated?</a></h2></section></div></main>${phoneBar(report)}`
  );
}
