/* /report_polis2_beta/<report id>/unclustered_comments. Work only from the report the
   reader received. A comment can belong to several topics, at different levels.
   Whether it made a collective statement has no bearing on membership. */
import { swarm } from "./charts.js";
import { freshnessNotice } from "./freshness.js";
import { bars, dotMark, picture } from "./marks.js";
import { COMMENT_ORDERS, commentOrders } from "./overview.js";
import { esc, num, plural } from "./words.js";

export function unclustered(report) {
  const placed = new Set();
  for (const topic of report.topics) for (const c of topic.comments) placed.add(c.id);
  return report.comments.filter((c) => !placed.has(c.id));
}

const kinds = { yes: "consensus on agreeing", no: "consensus on disagreeing", not: "below threshold", few: "too few votes" };
const count = (c) => `<span class="im"><b>${num(c.important)}</b> of ${num(c.voters)}</span>`;

/* Rank either side. The denominator includes passes. For distinctiveness compare
   against the remaining groups pooled by voters, excluding ungrouped votes. */
export function groupChoice(report, c, index, distinctive) {
  const own = c.g[index];
  const others = c.g.filter((_, i) => i !== index);
  const rest = [0, 1, 2, 3].map((j) => others.reduce((n, v) => n + v[j], 0));
  let score = -1;
  let side;
  for (const j of [0, 1]) {
    if (own[3] < 10 || own[j] < 5 || (distinctive && rest[3] < 10)) continue;
    const share = (v) => (v[j] + 1) / (v[3] + 2);
    const value = share(own) / (distinctive ? share(rest) : 1);
    // A small group can gain a spurious lead from smoothing alone.
    if (distinctive && (value <= 1 || own[j] * rest[3] <= rest[j] * own[3])) {
      score = Math.max(score, 0);
      continue;
    }
    if (value > score) {
      score = value;
      side = j;
    }
  }
  if (side === undefined) return { score, label: score < 0 ? "Too few votes" : "" };
  const result = (name, v) => `${name} ${num(v[side])} of ${num(v[3])}`;
  let label = `${side ? "Disagree" : "Agree"} · ${result(report.groups[index].label, own)}`;
  if (others.length) label += " · " + result(others.length === 1 ? report.groups[1 - index].label : "Other groups", rest);
  return { score, label };
}

function groupMenu(report, comments) {
  if (report.groups.length < 2) return "";
  const options = report.groups.map((g, i) => {
    if (!comments.some((c) => groupChoice(report, c, i, false).score > 0)) return "";
    const wide = `<option value="held-${i}">Widely held in ${esc(g.label)}</option>`;
    const distinct = `<option value="distinct-${i}">Distinctive of ${esc(g.label)}</option>`;
    return wide + (comments.some((c) => groupChoice(report, c, i, true).score > 0) ? distinct : "");
  }).join("");
  return options ? `<select aria-label="Order by opinion group"><option value="" disabled selected>By group</option>${options}</select>` : "";
}

export function rows(report, comments, order) {
  const group = /^(held|distinct)-(\d+)$/.exec(order);
  const items = comments.map((c) => ({ c, choice: group && groupChoice(report, c, Number(group[2]), group[1] === "distinct") }));
  items.sort((a, b) => group ? b.choice.score - a.choice.score || b.c.voters - a.c.voters : COMMENT_ORDERS[order][1](a.c, b.c));
  return items.map(({ c, choice }) => {
    const note = choice?.label ? `<span class="group-line">${esc(choice.label)}</span>` : "";
    const votes = c.g.length ? c.g.map((v, i) => `Group ${report.groups[i].label}: ${v[0]} agree, ${v[1]} disagree, ${v[2]} pass`).join(". ") : plural(c.voters, "vote");
    const image = picture(report, c, "rows") || plural(c.voters, "vote");
    return `<li><button type="button" data-row="${c.id}" aria-expanded="false"><span>${esc(c.text)}${note}</span>` +
      `<span role="img" aria-label="${esc(votes)}" title="${esc(votes)}">${image}</span>${report.byImportance ? count(c) : ""}</button></li>`;
  }).join("");
}

function figure(comments) {
  const keys = Object.entries(kinds).filter(([kind]) => comments.some((c) => c.kind === kind));
  return '<figure class="plate fig"><div class="swarm"></div><ul class="lg">' +
    keys.map(([kind, name]) => `<li>${dotMark(kind)}${name}</li>`).join("") + '</ul><div class="peek" hidden></div></figure>';
}

export function unclusteredPage(report, links, comments = unclustered(report)) {
  const n = comments.length;
  const colours = n ? '<button type="button" class="colour" aria-pressed="false">Colour-blind</button>' : "";
  const title = `<header class="top" id="top">${colours}<p class="label"><a href="${links.report}" title="${esc(report.title)}">${esc(report.title || "The report")}</a></p>` +
    `<h1>Unclustered comments <span>${num(n)} of ${num(report.comments.length)}</span></h1></header>`;
  const head = `<main class="stats unclustered">${title}${freshnessNotice(report)}`;
  if (!n) return head + `<p>${report.comments.length ? "Every comment in this report belongs to a topic." : "There are no comments in this report."}</p></main>`;
  const orders = commentOrders(report);
  const options = orders.map((k, i) => `<button type="button" data-comments="${k}" aria-pressed="${!i}">${COMMENT_ORDERS[k][0]}</button>`);
  const tools = orders.length === 1 ? `<span class="note">${COMMENT_ORDERS[orders[0]][0]}</span>` : `<div class="seg" role="group" aria-label="Sort comments">${options.join("")}${groupMenu(report, comments)}</div>`;
  const legend = report.groups.length ? '<span><i class="sw a"></i>Agree <i class="sw d"></i>Disagree</span>' : "";
  const columns = `<div class="columns">${legend}${report.byImportance ? '<span class="im">Important</span>' : ""}</div>`;
  return head + (report.groups.length ? figure(comments) : "") +
    `<section aria-label="Unclustered comments"><div class="tools">${tools}${columns}<p class="note" hidden></p></div>` +
    `<ol>${rows(report, comments, orders[0])}</ol></section></main>`;
}

export function wireUnclustered(root, report, keepStill, comments) {
  const get = (selector) => root.querySelector(selector);
  const list = get("ol");
  if (!list) return;
  const chart = get(".swarm");
  const peek = get(".peek");
  const tools = get(".tools");
  const group = get("select");
  const colour = get(".colour");
  colour.addEventListener("click", () => {
    colour.setAttribute("aria-pressed", String(document.documentElement.toggleAttribute("data-cvd")));
  });

  function clear() {
    get(".ev")?.remove();
    get(".pt2.on")?.classList.remove("on");
    get('[aria-expanded="true"]')?.setAttribute("aria-expanded", "false");
    if (peek) peek.hidden = true;
  }
  function toggle(target) {
    const dot = target.hasAttribute("data-dot");
    const c = report.byId.get(Number(dot ? target.dataset.dot : target.dataset.row));
    const open = target.getAttribute("aria-expanded") === "true";
    keepStill(dot ? chart : target, () => {
      clear();
      if (open) return;
      const box = document.createElement("div");
      box.className = "ev";
      const detail = report.byImportance ? `<p class="meta">Important to ${count(c)}</p>` : "";
      box.innerHTML = (dot ? `<p class="ev-t">${esc(c.text)}</p>${detail}` : "") + bars(report, c, "div", { votesOnly: true });
      (dot ? chart.parentElement : target.parentElement).append(box);
      target.setAttribute("aria-expanded", "true");
      get(`[data-dot="${c.id}"]`)?.classList.add("on");
    });
  }
  list.addEventListener("click", (event) => {
    const row = event.target.closest("[data-row]");
    if (row && !window.getSelection()?.toString()) toggle(row);
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") clear();
  });

  function sort(order) {
    clear();
    for (const b of tools.querySelectorAll("button")) b.setAttribute("aria-pressed", String(b.dataset.comments === order));
    if (group) group.value = order.includes("-") ? order : "";
    const note = tools.querySelector("p.note");
    note.hidden = !group?.value;
    note.textContent = note.hidden ? "" : order.startsWith("distinct")
      ? "Relative to other groups · 10+ votes in each comparison pool, 5+ in the direction shown"
      : "Share of group votes · 10+ votes in the group, 5+ in the direction shown";
    list.innerHTML = rows(report, comments, order);
    if (tools.parentElement.getBoundingClientRect().top < 0) tools.parentElement.scrollIntoView({ behavior: "instant" });
  }
  tools.addEventListener("click", (e) => {
    if (e.target.dataset.comments) sort(e.target.dataset.comments);
  });
  group?.addEventListener("change", () => sort(group.value));
  if (chart) wireChart(chart, peek, report, comments, toggle);
}

/* Tab to the plot once, then move between comments from left to right. */
function wireChart(chart, peek, report, comments, toggle) {
  const text = (d) => {
    const c = report.byId.get(Number(d.dataset.dot));
    return `${c.text} · ${plural(c.voters, "vote")} · ${kinds[c.kind]}`;
  };
  let width = 0;
  let dots = [];
  function draw() {
    if (!chart.clientWidth || width === chart.clientWidth) return;
    width = chart.clientWidth;
    const current = chart.querySelector('[tabindex="0"]')?.dataset.dot;
    const open = chart.querySelector('[aria-expanded="true"]')?.dataset.dot;
    const selected = chart.querySelector(".on")?.dataset.dot;
    const focused = chart.contains(document.activeElement);
    chart.innerHTML = swarm(report, { comments }, width, { unclustered: true });
    dots = [...chart.querySelectorAll("[data-dot]")].sort((a, b) => a.cx.baseVal.value - b.cx.baseVal.value || a.cy.baseVal.value - b.cy.baseVal.value);
    for (const d of dots) {
      d.setAttribute("role", "button");
      d.setAttribute("aria-label", text(d));
      d.setAttribute("tabindex", (current ? d.dataset.dot === current : d === dots[0]) ? "0" : "-1");
      d.setAttribute("aria-expanded", String(d.dataset.dot === open));
      d.classList.toggle("on", d.dataset.dot === selected);
    }
    peek.hidden = true;
    if (focused) chart.querySelector('[tabindex="0"]').focus({ preventScroll: true });
  }
  draw();
  new ResizeObserver(() => requestAnimationFrame(draw)).observe(chart);

  function preview(d) {
    if (!d.matches("[data-dot]:not(.on)")) return;
    peek.textContent = text(d);
    peek.hidden = false;
    const pt = d.getBoundingClientRect();
    const fig = chart.parentElement.getBoundingClientRect();
    const x = pt.left + pt.width / 2 - fig.left;
    peek.style.left = Math.max(6, Math.min(fig.width - peek.offsetWidth - 6, x - peek.offsetWidth / 2)) + "px";
    peek.style.top = (pt.top > peek.offsetHeight + 12 ? pt.top - fig.top - peek.offsetHeight - 10 : pt.bottom - fig.top + 10) + "px";
  }
  chart.addEventListener("pointerover", (e) => { if (e.pointerType !== "touch") preview(e.target); });
  chart.addEventListener("focusin", (e) => { if (e.target.matches(":focus-visible")) preview(e.target); });
  const hide = () => (peek.hidden = true);
  chart.addEventListener("pointerout", hide);
  chart.addEventListener("focusout", hide);
  window.addEventListener("scroll", hide, { passive: true });

  function choose(d) {
    chart.querySelector('[tabindex="0"]').setAttribute("tabindex", "-1");
    d.setAttribute("tabindex", "0");
  }
  chart.addEventListener("click", (e) => {
    let d = e.target.closest("[data-dot]");
    if (!d && matchMedia("(pointer: coarse)").matches) {
      let best = 16;
      for (const candidate of dots) {
        const b = candidate.getBoundingClientRect();
        const distance = Math.hypot(e.clientX - b.left - b.width / 2, e.clientY - b.top - b.height / 2);
        if (distance < best) {
          best = distance;
          d = candidate;
        }
      }
    }
    if (d) {
      choose(d);
      toggle(d);
    }
  });
  chart.addEventListener("keydown", (e) => {
    if (!e.target.matches("[data-dot]")) return;
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      toggle(e.target);
      return;
    }
    if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) return;
    e.preventDefault();
    const step = e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 1;
    const next = dots[(dots.indexOf(e.target) + step + dots.length) % dots.length];
    choose(next);
    next.focus();
  });
}
