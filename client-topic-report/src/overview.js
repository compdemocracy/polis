/* /report_polis2_beta/<report id>: a table of contents, how to read it, how the
   groups differ, the collective statements, and the topics by importance and
   consensus, every one open. A topic with no narrative report and no statement
   has its numbers, and in the table, where those would be, the words that it can
   be generated with an Anthropic key. */
import { freshnessNotice } from "./freshness.js";
import { hasScatter } from "./charts.js";
import { DRAWINGS, commentRows, dotMark, evidence, picture } from "./marks.js";
import { groupsSection } from "./groups.js";
import { finding } from "./report.js";
import { cards, methodLink, rejectedWords, sentence, statementKind, swarmBox, votesLegend } from "./parts.js";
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

/* ---- the plot ---- */
function plot(report) {
  if (!hasScatter(report)) return "";
  const any = (f) => report.topics.some(f);
  const key = (cls, text) => `<span><i class="sw ${cls} round"></i>${text}</span>`;
  return (
    '<figure class="plate fig wide"><figcaption>Importance and group-informed consensus, by topic</figcaption><div class="scatter" data-scatter></div><p class="key">' +
    (any((t) => t.statement) ? key("s-agree", "a collective statement") : "") +
    (any((t) => !t.statement && t.included.length) ? key("s-some", `comments with enough consensus to include${any((t) => t.statement) ? ", no statement" : ""}`) : "") +
    (any((t) => !t.included.length) ? key("s-hollow", "no comment with enough") : "") +
    `<span>${report.narratives.length ? "<b>Bold:</b> has a narrative report. " : ""}A larger circle has more comments. The dotted lines are the whole conversation.</span><span class="only-s">The numbers are the topics’ places in the list below.</span></p></figure>`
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
  const places = `<figure class="loc" data-places="${t.id}" hidden></figure>`;
  const narrative = t.narrative ? `<h4 class="kind">Narrative report</h4>${lead(report, t)}${place(t)}<div class="two"><div>${prose(report, t)}</div>${places}</div>` : place(t);
  return `<div class="in">${statement}${narrative}${figure(report, t)}${t.chart ? every(t, "in this topic ") : ""}</div>`;
}

/* Every comment of a topic, in one of a few orders. */
/* What is not known counts as least; of equals the comment more people voted on is first. */
const known = (v) => (v === null ? 0 : v);
const COMMENT_ORDERS = {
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

/* Every row is open from the start; a reader can close it. */
function row(report, links, t) {
  const important = !report.byImportance ? "" : `<span class="c-i"><b class="ml">Important</b>${shareBar(report, t)}<em>${t.importance === null ? "" : pct(t.importance)}</em></span>`;
  const consensus = !report.groups.length ? "" : `<span class="c-g"><b class="ml">Consensus</b><span class="swarm mini" data-swarm="${t.id}" data-mini></span><em>${t.consensus.toFixed(2)}</em></span>`;
  const texts = t.narrative || t.statement ? (t.narrative ? "<b>Narrative report</b>" : "") + (t.statement ? '<b><i class="sw round s-agree"></i>Collective statement</b>' : "") : "<span>Generate this with your Anthropic key</span>";
  return (
    `<section class="sr${t.narrative ? " full" : ""} open" id="t-${t.id}" data-topic="${t.id}"><h3><button type="button" class="sr-h" aria-expanded="true"><span class="rk">${t.place}</span>` +
    `<span class="nm">${esc(t.name)}${t.inside ? `<small>in ${esc(t.inside.name)}</small>` : ""}</span>` +
    `<span class="c-n">${plural(t.comments.length, "comment")}<small>${plural(t.votes, "vote")}</small><small>average ${num(Math.round(t.votes / t.comments.length))} per comment</small></span>` +
    `${important}${consensus}<span class="c-l">${texts}</span></button></h3><div class="sr-b">${topicBody(report, links, t)}</div></section>`
  );
}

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

function stripLegend(report) {
  const has = (kind) => report.topics.flatMap((t) => t.comments).filter((c) => c.kind === kind);
  const li = (mark, text) => `<li>${mark}${text}</li>`;
  const yes = has("yes");
  const no = has("no");
  const agreeing = yes.every((c) => c.sameSide || report.groups.length === 1) ? `: ${report.say.agree}` : "";
  return (
    `<ul class="lg ls"><li>Each dot is a comment.</li><li><b>Dashed:</b>&nbsp;the inclusion threshold</li>` +
    (report.statements.length ? li(dotMark("yes", true), "in the collective statement") : "") +
    (yes.length ? li(dotMark("yes"), "enough consensus to include" + agreeing) : "") +
    (no.length ? li(dotMark("no"), rejectedWords(report, no) === report.say.disagree ? `enough to include: ${report.say.disagree}` : "enough to include, on disagreeing") : "") +
    (has("not").length ? li(dotMark("not"), "not enough consensus to include") : "") +
    (has("few").length ? li(dotMark("few"), "too few votes") : "") +
    "</ul>"
  );
}

function table(report, links) {
  if (!report.topics.length) return "";
  const sorts = topicOrders(report).map(([key, name], i) => `<button type="button" data-sort="${key}" ${pressed(i === 0)}>${name}</button>`).join("");
  const head =
    '<div class="th" aria-hidden="true"><span></span><span>Topic</span><span>Comments and votes</span>' +
    (report.byImportance ? '<span class="imp">Important: share of votes</span>' : "") +
    (report.groups.length ? `<span class="cg-h">Group-informed consensus<i><u>← ${report.say.disagree}</u><u>${report.say.agree} →</u></i></span>` : "") +
    "<span></span></div>";
  const key = report.byImportance ? `<p class="key"><span><i class="sw imp-sw"></i>share of votes that said important; the line is the whole conversation, ${pct(report.importance)}</span></p>` : "";
  const without = (report.byImportance ? "" : " noimp") + (report.groups.length ? "" : " nogroups");
  return `<section class="table${without}" id="table"><div class="bar2"><h2>Topics</h2><div class="seg sorts" role="group" aria-label="Order">${sorts}</div></div>${head}${report.groups.length ? stripLegend(report) : ""}<div class="trs">${report.topics.map((t) => row(report, links, t)).join("")}</div>${key}</section>`;
}

/* ---- how to read it ---- */
function reading(report) {
  const c = example(report);
  if (!c) return "";
  const where = report.models.length ? "After a sentence stand the votes it rests on, one small picture for each comment." : "Beside a comment in a list stands a small picture of its votes.";
  const pictures = report.groups.length ? `<p>${where} <b>Choose any of them to read the comment.</b></p>${votesLegend()}` : "";
  const which = report.byImportance ? '<p><span class="imp">Violet is importance</span>: the people who ticked “important” as they voted. This is the comment important to the most people:</p>' : "<p>This is the comment the most people voted on:</p>";
  const sw = (cls, text) => `<span><i class="sw ${cls}"></i>${text}</span>`;
  return (
    `<section class="text" id="read"><h2>How to read it</h2>${pictures}${which}<div class="ev is-open">${evidence(report, c, false)}</div>` +
    '<p class="note">Each bar is drawn twice. Above, the whole group, with those who never saw the comment left empty. Below, the votes of those who did.</p>' +
    `<p class="key votes">${sw("a", "Agree")}${sw("d", "Disagree")}${sw("p", "Pass")}${sw("u", "Did not see it")}</p></section>`
  );
}

/* The comments the groups voted on most differently, of those enough people voted on; it stands in how the groups differ. */
function apart(report) {
  if (report.groups.length < 2) return "";
  const least = Math.min(100, report.people / 4);
  const chosen = report.comments
    .filter((c) => c.stand === "opposed" && c.voters >= least)
    .sort((a, b) => b.distance - a.distance)
    .slice(0, 6)
    .sort((a, b) => b.share[0] - a.share[0]);
  if (!chosen.length) return "";
  const which = chosen.length === 1 ? "the comment" : `the ${chosen.length} comments`;
  return `<figure class="plate fig" id="apart"><figcaption>What sets the groups apart: ${which} they voted on most differently</figcaption>${commentRows(report, chosen, false)}</figure>`;
}

/* The statements, most important topic first; then those that rest on a comment
   all groups disagree with, which is consensus too, under a heading of their own. */
function statements(report, links) {
  if (!report.statements.length) return "";
  const rejects = (t) => t.cites.some((id) => report.byId.get(id).kind === "no" && report.byId.get(id).sameSide);
  const second = report.statements.every(rejects) ? [] : report.statements.filter(rejects);
  const first = report.statements.filter((t) => !second.includes(t));
  return (
    `<section id="statements"><h2>Collective statements</h2><div class="units">${cards(report, links, first)}</div></section>` +
    (second.length
      ? `<section id="reject"><h2>When all groups disagree</h2><p>When all groups disagree with a comment, that is consensus too, and it can be in a statement. This conversation has ${spelled(second.length)}.</p><div class="units${second.length === 1 ? " single" : ""}">${cards(report, links, second)}</div></section>`
      : "")
  );
}

/* ---- the contents, at the top: each part of the page that is there ---- */
/* The contents list the topics by name under their entries only in a report with at most this many topics; above it an entry shows its count alone. */
export const CONTENTS_LISTS_TOPICS_UP_TO = 10;

function contents(report, links, has) {
  const item = (href, words, sub = "") => `<li><a href="${href}">${words}</a>${sub}</li>`;
  const small = report.topics.length <= CONTENTS_LISTS_TOPICS_UP_TO;
  const list = (topics, prefix) => (small && topics.length ? `<ul class="sub">${topics.map((t) => `<li><a href="#${prefix}${t.id}">${esc(t.name)}</a></li>`).join("")}</ul>` : "");
  const count = (n) => ` <small>${n}</small>`;
  const narratives = report.topics.filter((t) => t.narrative);
  return (
    '<nav class="toc" id="contents" aria-label="Contents"><p class="label">Contents</p><ol>' +
    item("#top", "Overview") +
    (has.read ? item("#read", "How to read it") : "") +
    (has.differ ? item("#differ", "How the groups differed", has.apart ? '<ul class="sub"><li><a href="#apart">What sets the groups apart</a></li></ul>' : "") : "") +
    (narratives.length ? item(`#t-${narratives[0].id}`, "Narrative reports" + count(narratives.length), list(narratives, "t-")) : "") +
    (report.statements.length ? item("#statements", "Collective statements" + count(report.statements.length), list(report.statements, "s-")) : "") +
    (report.topics.length ? item("#table", "Every topic" + count(report.topics.length), list(report.topics, "t-")) : "") +
    item(links.how, "How was this generated?") +
    "</ol></nav>"
  );
}

/* On a phone, once the contents have scrolled away: back to the top, back to the start of the part being read, and the order of the topics. */
function phoneBar(report) {
  const sort = report.topics.length
    ? `<label><span>Sort</span><select data-sort-select>${topicOrders(report)
        .map(([key, name]) => `<option value="${key}">${name}</option>`)
        .join("")}</select></label>`
    : "";
  return `<div class="pbar" hidden><button type="button" data-to="top">↑ Top</button><button type="button" data-to="section">↑ Section</button>${sort}</div>`;
}

export function overviewPage(report, links) {
  const read = reading(report);
  const apartFigure = apart(report);
  const differ = groupsSection(report, apartFigure);
  const has = { read: !!read, differ: !!differ, apart: !!apartFigure };
  return (
    `<main class="stats vals">${header(report)}${freshnessNotice(report)}${contents(report, links, has)}<div class="col">${read}</div>${differ}${drawingChooser(report)}` +
    `${statements(report, links)}${plot(report)}${table(report, links)}` +
    `<div class="col"><section class="text" id="made"><h2><a href="${links.how}">How was this generated?</a></h2></section></div></main>${phoneBar(report)}`
  );
}
