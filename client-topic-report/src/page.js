/* The script of /report_polis2_beta/<report id>, the two addresses under it and
   /collective_statements_polis2_beta/<report id>: reads the report once, draws the
   page the address names, and answers what is chosen on it. */
import { locator, scatter, swarm } from "./charts.js";
import { callout, lane, ownMark } from "./groups.js";
import { bars, evidence, picture, pictureButton, voteMark } from "./marks.js";
import { howPage } from "./how.js";
import { addresses, fromAddress, readPlaces, readReport, TEXT } from "./load.js";
import { commentOrders, everyComment, firstOrdered, overviewPage, topicBody, topicOrders, TOPICS_AT_A_TIME } from "./overview.js";
import { citations, readDocument } from "./report.js";
import { statementPage } from "./statement.js";
import { statementsPage } from "./statements.js";
import { num, plural } from "./words.js";

const root = document.getElementById("report");
const all = (selector, inside = document) => [...inside.querySelectorAll(selector)];
const address = fromAddress(location.pathname);
const links = { ...addresses(address.reportId), host: location.hostname };
const press = (buttons, chosen) => buttons.forEach((b) => b.setAttribute("aria-pressed", b === chosen ? "true" : "false"));

let report = null;
let drawing = "rows";
const places = new Map(); // each topic's number in the list below the plot

function message(text) {
  root.innerHTML = '<main class="stats"><p class="message" role="status"></p></main>';
  root.querySelector("[role=status]").textContent = text;
  root.dataset.state = "message";
}

/* ---- charts: drawn for the width they have, and again when it changes ---- */
function drawSwarm(el) {
  const W = Math.floor(el.clientWidth);
  if (!W || el.dataset.width === String(W)) return;
  el.dataset.width = W;
  const t = report.topicById.get(el.dataset.swarm);
  el.innerHTML = swarm(report, t, W, { cites: t.statement ? citations(t.statement.sentences) : null, numbered: el.hasAttribute("data-numbered"), mini: el.hasAttribute("data-mini") });
}
const context = document.createElement("canvas").getContext("2d");
function measure(words, size, weight) {
  context.font = `${weight} ${size}px ${getComputedStyle(document.body).fontFamily}`;
  return context.measureText(words).width;
}
function drawScatter(el, again = false) {
  const W = Math.floor(el.clientWidth);
  if (!W || (el.dataset.width === String(W) && !again)) return;
  el.dataset.width = W;
  el.innerHTML = scatter(report, W, places, measure);
}
function drawLane(el) {
  const W = Math.floor(el.clientWidth);
  if (!W || el.dataset.width === String(W)) return;
  el.dataset.width = W;
  el.innerHTML = lane(report, report.byId.get(Number(el.dataset.lane)), W);
}
const drawChart = (el) => (el.hasAttribute("data-scatter") ? drawScatter(el) : el.hasAttribute("data-lane") ? drawLane(el) : drawSwarm(el));
// In the next frame: a chart changes its own height, which the observer would report as a loop.
const resized = new ResizeObserver((entries) => requestAnimationFrame(() => entries.forEach((e) => drawChart(e.target))));
function watch(inside) {
  all("[data-swarm], [data-scatter], [data-lane]", inside).forEach((el) => {
    drawChart(el);
    resized.observe(el);
  });
}

/* ---- one comment at a time, opened beside what was chosen ---- */
function closeComment() {
  all(".ev[data-open]").forEach((x) => x.remove());
  all("[data-picture][data-open]").forEach((s) => {
    delete s.dataset.open;
    s.innerHTML = picture(report, report.byId.get(Number(s.dataset.picture)), drawing);
  });
  all('[data-comment][aria-expanded="true"]').forEach((b) => b.setAttribute("aria-expanded", "false"));
  all(".pt2.on").forEach((d) => d.classList.remove("on"));
}
/* `withStatus` is false for a comment opened from a sentence in a group card of how the groups differ: there it has no status line. */
function box(id, withStatus = true) {
  const el = document.createElement("div");
  el.className = "ev";
  el.dataset.open = id;
  el.innerHTML = evidence(report, report.byId.get(id), withStatus);
  return el;
}
/* What was chosen stays where it is on the screen. */
function keepStill(el, change) {
  const before = el.getBoundingClientRect().top;
  change();
  const by = el.getBoundingClientRect().top - before;
  if (Math.abs(by) > 1) window.scrollBy({ top: by, behavior: "instant" });
}
function openFromButton(b) {
  const open = b.getAttribute("aria-expanded") === "true";
  keepStill(b, () => {
    closeComment();
    if (open) return;
    const id = Number(b.dataset.comment);
    const pic = b.querySelector("[data-picture]");
    b.setAttribute("aria-expanded", "true");
    // A row of the comments most representative of the groups: its bars in place of its mini graphic.
    if (pic) {
      pic.dataset.open = id;
      pic.innerHTML = bars(report, report.byId.get(id), "span");
      return;
    }
    const el = box(id, !b.closest("#differ .gc"));
    const item = b.closest(".every li");
    if (item) item.append(el);
    else b.closest("p").after(el);
  });
}
function openFromDot(d) {
  const open = d.classList.contains("on");
  const chart = d.closest(".swarm");
  keepStill(chart, () => {
    closeComment();
    if (open) return;
    const id = Number(d.dataset.dot);
    const t = report.topicById.get(chart.dataset.swarm);
    const el = box(id);
    if (t.statement && t.included.some((c) => c.id === id)) {
      const p = document.createElement("p");
      p.className = "inst";
      // Once a comment was taken out of the report, with its sentences, what the model used is not known.
      const not = report.heldBack ? "It is not in the collective statement." : "The collective statement does not use it.";
      p.textContent = t.cites.includes(id) ? "It is in the collective statement." : `It had enough consensus to include. ${not}`;
      el.append(p);
    }
    chart.after(el);
    d.classList.add("on");
  });
}

/* ---- the rows of the table ---- */
let onMap = null;
function fillPlaces(inside) {
  all("[data-places]", inside).forEach(async (el) => {
    onMap = onMap || readPlaces(window.fetch.bind(window), address.reportId, report.run.job_id);
    const on = await onMap;
    const t = report.topicById.get(el.dataset.places);
    const drawn = on ? locator(report, t, on) : "";
    if (!drawn) return;
    const among = report.comments.filter((c) => on.has(c.id)).length;
    const own = t.comments.filter((c) => on.has(c.id)).length;
    // Closed at first, its caption the control that opens it: the narrative report is what shows.
    el.innerHTML = `<details><summary>Its ${plural(own, "comment")}, among all ${num(among)} placed by their wording</summary>${drawn}</details>`;
    el.hidden = false;
  });
}
function openRow(row, open = row.querySelector(".sr-h").getAttribute("aria-expanded") !== "true") {
  const body = row.querySelector(".sr-b");
  if (open && !body.firstChild) {
    body.innerHTML = topicBody(report, links, report.topicById.get(row.dataset.topic));
    redraw(body);
  }
  row.querySelector(".sr-h").setAttribute("aria-expanded", open ? "true" : "false");
  row.classList.toggle("open", open);
  body.hidden = !open;
  if (open) {
    watch(body);
    fillPlaces(body);
  }
}

/* ---- the topics shown: the first in the order chosen, and more at each "Next" ---- */
function show(row) {
  row.hidden = false;
  if (!row.querySelector(".sr-b").firstChild && row.querySelector(".sr-h").getAttribute("aria-expanded") === "true") openRow(row, true);
}
function moreLeft() {
  const more = document.querySelector(".topics-next");
  if (more) more.hidden = !document.querySelector(".trs > .sr[hidden]");
}
function next() {
  all(".trs > .sr[hidden]").slice(0, TOPICS_AT_A_TIME).forEach(show);
  moreLeft();
}

/* What a # of the report named before its collective statements were inside their
   topics: a statement, now its topic; the part of them, the first topic with one. */
function moved(id) {
  if (address.view !== "report" || document.getElementById(id)) return id;
  const statement = /^s-([0-9]+_[0-9]+)$/.exec(id);
  if (statement) return "t-" + statement[1];
  const first = (id === "statements" || id === "reject") && firstOrdered(report).find((t) => t.statement);
  return first ? "t-" + first.id : id;
}
/* Goes to what the address's # names: a topic, opened, or a section. */
function goToHash(behavior) {
  const id = moved(location.hash.slice(1));
  const el = /^[a-z]+(-[0-9]+_[0-9]+)?$/.test(id) ? document.getElementById(id) : null;
  if (!el || !root.contains(el)) return;
  el.scrollIntoView({ behavior });
  if (!el.matches(".sr")) {
    el.setAttribute("tabindex", "-1"); // the keyboard goes on from here
    el.focus({ preventScroll: true });
    return;
  }
  if (el.hidden) {
    // A topic beyond those shown (from the contents, the plot or a link in a topic): shown where it stands in the order.
    el.hidden = false;
    moreLeft();
  }
  openRow(el, true);
  el.scrollIntoView({ behavior });
  el.querySelector(".sr-h").focus({ preventScroll: true });
}
/* A step that Back undoes. */
function go(id) {
  if (location.hash !== "#" + id) history.pushState(null, "", "#" + id);
  goToHash("auto");
}
function sort(b) {
  const [, , order] = topicOrders(report).find(([key]) => key === b.dataset.sort);
  const list = document.querySelector(".trs");
  report.topics
    .slice()
    .sort(order)
    .forEach((t, i) => {
      const row = document.getElementById("t-" + t.id);
      list.append(row);
      places.set(t.id, i + 1);
    });
  all(".trs > .sr").forEach((row, i) => (i < TOPICS_AT_A_TIME ? show(row) : (row.hidden = true)));
  moreLeft();
  press(all("[data-sort]"), b);
  all("[data-sort-select]").forEach((s) => (s.value = b.dataset.sort));
  all("[data-scatter]").forEach((el) => drawScatter(el, true));
}

/* ---- the bar at the top of a phone ---- */
function toTop() {
  window.scrollTo({ top: 0 });
  history.replaceState(null, "", location.pathname + location.search);
  const h1 = document.querySelector("h1");
  h1.setAttribute("tabindex", "-1");
  h1.focus({ preventScroll: true });
}
/* The part being read: the last part, or opened topic, whose start is above the bar's lower edge. */
function sectionNow() {
  const bar = document.querySelector(".pbar");
  const line = (bar ? bar.getBoundingClientRect().bottom : 0) + 1;
  const parts = all("#top, #contents, #differ, #table, #made, .sr:not([hidden])");
  return parts.filter((el) => el.getBoundingClientRect().top <= line).pop() || parts[0];
}
function sortFromBar(select) {
  const b = document.querySelector(`[data-sort="${select.value}"]`);
  if (!b) return;
  sort(b);
  document.getElementById("table").scrollIntoView();
}

/* ---- every comment of a topic, when it is opened ---- */
function fillComments(details, order) {
  const t = report.topicById.get(details.dataset.every);
  const again = details.contains(document.activeElement) && document.activeElement.matches("[data-comments]");
  details.querySelector("div").innerHTML = everyComment(report, t, order, (c) => pictureButton(report, c, drawing));
  if (again) details.querySelector(`[data-comments="${order}"]`).focus({ preventScroll: true });
}

/* ---- the choices at the top ---- */
function redraw(inside = document) {
  if (drawing === "rows" && inside !== document) return;
  all(".ev-b", inside).forEach((b) => (b.innerHTML = picture(report, report.byId.get(Number(b.dataset.comment)), drawing)));
  all("[data-picture]:not([data-open])", inside).forEach((s) => (s.innerHTML = picture(report, report.byId.get(Number(s.dataset.picture)), drawing)));
  all("[data-key]", inside).forEach((k) => (k.innerHTML = callout(report, report.byId.get(Number(k.dataset.key)), drawing)));
  all("[data-own]", inside).forEach((s) => (s.innerHTML = ownMark(report, Number(s.dataset.own), drawing)));
  all("[data-vote]", inside).forEach((m) => (m.outerHTML = voteMark(report, m.dataset.vote, drawing)));
}

/* Share: the address of the statement's own page, through the phone's own share or onto the clipboard. */
function share(b) {
  const url = new URL(links.statement(b.dataset.share), location.href).href;
  const t = report.topicById.get(b.dataset.share);
  if (navigator.share && matchMedia("(pointer: coarse)").matches) {
    navigator.share({ title: t.name, url }).catch(() => {});
    return;
  }
  const say = (words) => {
    b.textContent = words;
    setTimeout(() => (b.textContent = "Share"), 1800);
  };
  const copy = () => {
    const input = document.createElement("input");
    input.value = url;
    document.body.append(input);
    input.select();
    const copied = document.execCommand("copy");
    input.remove();
    say(copied ? "Link copied" : "Copy failed");
  };
  if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(url).then(() => say("Link copied"), copy);
  else copy();
}

const ACTIONS = [
  ["[data-dot]", openFromDot],
  ["[data-comment]", openFromButton],
  ["[data-share]", share],
  ["[data-go]", (el) => go("t-" + el.dataset.go)],
  [".sr-h", (el) => openRow(el.closest(".sr"))],
  ["[data-sort]", sort],
  ["[data-more]", next],
  ["[data-to]", (el) => (el.dataset.to === "top" ? toTop() : sectionNow().scrollIntoView())],
  ["[data-comments]", (el) => fillComments(el.closest(".every"), el.dataset.comments)],
  [
    "[data-colours]",
    (el) => {
      document.documentElement.toggleAttribute("data-cvd", el.dataset.colours === "cvd");
      press(all("[data-colours]"), el);
    },
  ],
  [
    "[data-drawing]",
    (el) => {
      drawing = el.dataset.drawing;
      redraw();
      press(all("[data-drawing]"), el);
    },
  ],
];

function listen() {
  document.addEventListener("click", (event) => {
    const link = event.target.closest('a[href^="#"]:not(.totop)');
    if (link) {
      event.preventDefault();
      go(link.getAttribute("href").slice(1));
      return;
    }
    for (const [selector, act] of ACTIONS) {
      const el = event.target.closest(selector);
      if (el) {
        act(el);
        return;
      }
    }
  });
  window.addEventListener("popstate", () => goToHash("instant"));
  document.addEventListener("change", (event) => {
    if (event.target.matches("[data-sort-select]")) sortFromBar(event.target);
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") closeComment();
  });
  document.addEventListener(
    "toggle",
    (event) => {
      const d = event.target;
      if (d.matches && d.matches("details.every") && d.open && !d.querySelector("div").firstChild) fillComments(d, commentOrders(report)[0]);
    },
    true,
  );
  const top = document.querySelector(".totop");
  const bar = document.querySelector(".pbar");
  const toc = document.getElementById("contents");
  const showTop = () => {
    top.hidden = window.scrollY < window.innerHeight;
    if (bar && toc) bar.hidden = toc.getBoundingClientRect().bottom > 0;
  };
  window.addEventListener("scroll", showTop, { passive: true });
  top.addEventListener("click", (event) => {
    event.preventDefault();
    toTop();
  });
}

function draw() {
  const t = address.topic && report.topicById.get(address.topic);
  if ((address.view === "statement" && !(t && t.statement)) || (address.view === "statements" && !report.statements.length)) {
    message(TEXT.noStatement);
    const p = document.createElement("p");
    p.innerHTML = `<a href="${links.report}">The report</a>`;
    root.querySelector("main").append(p);
    return;
  }
  document.title = { report: report.title, how: `How was this generated? ${report.title}`, statement: t && `${t.name}: collective statement`, statements: `Collective statements: ${report.title}` }[address.view];
  firstOrdered(report).forEach((topic, i) => places.set(topic.id, i + 1));
  const html = { report: () => overviewPage(report, links), how: () => howPage(report, links), statement: () => statementPage(report, links, t), statements: () => statementsPage(report, links) }[address.view]();
  root.innerHTML = html + '<a class="totop" href="#top" hidden>↑ Back to top</a>';
  listen();
  watch(root);
  fillPlaces(root);
  if (address.view === "report" || address.view === "statements") goToHash("instant");
  root.dataset.state = "report";
}

async function start() {
  const answer = await readReport(window.fetch.bind(window), address.reportId);
  if (!answer.doc) {
    message(answer.text);
    return;
  }
  try {
    report = readDocument(answer.doc);
    draw();
  } catch (error) {
    message(TEXT.undrawable);
    throw error; // for the client error reporter
  }
}
start();
