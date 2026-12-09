/*
 * The charts: a topic's comments (swarm), and its mini version in a row of the
 * table, and the topics by importance and consensus (scatter). On the swarm, left
 * to right is all groups disagree to all groups agree, and the dashed lines are
 * the inclusion threshold.
 */
import { dot } from "./marks.js";
import { esc, num } from "./words.js";

/* ---- a topic's comments: up, more votes; larger, important to more of its voters ---- */

/* The share of a comment's voters who said important at which its dot is full size. */
const FULL_SIZE = 0.22;
/* The mini version: the same dots, threshold lines and votes scale, with no words
   or numbers around them, and its dots do not open a comment. Its height grows with
   the topic's comments: 32 px for one, 16 px more for each tenfold (48 at ten), and
   64 px from a hundred on. It is the least height at which, measured on both
   fixtures from 150 to 700 px wide, no topic's dots are pushed off their own place
   more than at 64 px (by more than half a pixel on average or a pixel at most). */
export const miniHeight = (n) => Math.min(64, Math.ceil(32 + 16 * Math.log10(Math.max(1, n))));

export function swarm(report, topic, W, { cites = null, numbered = false, mini = false } = {}) {
  const line = report.rule.consensus;
  const n = topic.comments.length;
  const cited = new Set(cites || []);
  const number = new Map(numbered ? topic.examples.map((c, i) => [c.id, i + 1]) : []);
  const left = mini ? 2 : 40;
  const right = mini ? 2 : 8;
  const top = mini ? 4 : 22;
  const height = mini ? miniHeight(n) - 5 : n > 100 ? 250 : n > 20 ? 168 : 118;
  const narrow = W < 470;
  const H = top + height + (mini ? 1 : narrow ? 40 : 24);
  const bottom = top + height;
  const [small, large] = mini ? (n > 100 ? [1.2, 3] : [1.6, 4]) : n > 100 ? [1.9, 5.2] : narrow ? [2.6, 7] : [3, 8.4];
  const pad = mini ? 3 : 6;
  const inset = mini ? 4 : 10;
  const radius = (c) => {
    if (c.kind === "few") return mini ? (n > 100 ? 1.8 : 2.4) : n > 100 ? 3 : 4.4;
    if (c.importance === null) return (small + large) / 2;
    return small + (large - small) * Math.sqrt(Math.min(1, c.importance / FULL_SIZE));
  };
  const x = (v) => left + pad + 2 + v * (W - left - right - 2 * pad - 4);
  const { lo, hi, ticks } = report.axis;
  const y = (v) => bottom - inset - ((Math.log(Math.max(lo, v)) - Math.log(lo)) / (Math.log(hi) - Math.log(lo))) * (height - 2 * inset);
  const xl = x(1 - line);
  const xr = x(line);
  const dots = topic.comments.map((c) => {
    const r = radius(c);
    const R = r + (cited.has(c.id) ? (mini ? 1.5 : n > 100 ? 2 : 2.8) : 0);
    const zone = c.consensus >= line ? "right" : c.consensus <= 1 - line ? "left" : "middle";
    return { c, r, R, zone, ring: cited.has(c.id), x: x(c.consensus), y: y(c.voters), x0: x(c.consensus), y0: y(c.voters) };
  });

  // Dots that would lie on one another are moved apart, never across a line. Fewer rounds when there are very many.
  const rounds = Math.max(8, Math.min(200, Math.round(2e7 / (n * n))));
  for (let round = 0; round < rounds; round++) {
    let moved = false;
    for (let i = 0; i < dots.length; i++) {
      for (let j = i + 1; j < dots.length; j++) {
        const a = dots[i];
        const b = dots[j];
        const need = a.R + b.R + 1.2;
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        if (dx >= need || dx <= -need || dy >= need || dy <= -need) continue;
        let d = Math.hypot(dx, dy);
        if (d >= need) continue;
        if (d < 0.01) {
          dx = (j % 2 ? 1 : -1) * 0.5;
          dy = 0.87;
          d = 1;
        }
        const push = ((need - d) / 2) * 0.9;
        a.x -= (dx / d) * push;
        a.y -= (dy / d) * push;
        b.x += (dx / d) * push;
        b.y += (dy / d) * push;
        moved = true;
      }
    }
    for (const o of dots) {
      if (round < 140) {
        o.x += (o.x0 - o.x) * 0.04;
        o.y += (o.y0 - o.y) * 0.04;
      }
      if (o.zone === "right") o.x = Math.max(o.x, xr + o.R + 1);
      else if (o.zone === "left") o.x = Math.min(o.x, xl - o.R - 1);
      else o.x = Math.max(xl + o.R + 1, Math.min(xr - o.R - 1, o.x));
      o.x = Math.max(left + o.R + 1, Math.min(W - o.R - 1, o.x));
      o.y = Math.max(top + o.R, Math.min(bottom - o.R - 1, o.y));
    }
    if (!moved) break;
  }

  const f1 = (v) => v.toFixed(1);
  const mid = (xl + xr) / 2;
  const arrow = (from, to) => {
    const d = to > from ? 1 : -1;
    return `<path class="ar" d="M${f1(from)} 8H${f1(to)}m${-4 * d} -3l${4 * d} 3l${-4 * d} 3"/>`;
  };
  let s = "";
  for (const v of ticks) s += `<line class="tk" x1="${left}" x2="${W}" y1="${f1(y(v))}" y2="${f1(y(v))}"/>` + (mini ? "" : `<text text-anchor="end" x="${left - 6}" y="${f1(y(v) + 4)}">${v < 10000 ? v : v / 1000 + "k"}</text>`);
  for (const v of [xl, xr]) s += `<line class="th2" x1="${f1(v)}" x2="${f1(v)}" y1="${top - 4}" y2="${bottom}"/>`;
  s += `<line class="ax" x1="${left}" x2="${W}" y1="${bottom}" y2="${bottom}"/>`;
  if (!mini) s += `<text x="0" y="12">votes</text><text text-anchor="middle" x="${f1(mid)}" y="12">inclusion threshold</text>` + arrow(mid - 60, xl + 3) + arrow(mid + 60, xr - 3);
  for (const o of dots) {
    const X = +f1(o.x);
    const Y = +f1(o.y);
    s += dot(o.c.kind, X, Y, o.r, mini ? "" : ` data-dot="${o.c.id}"`) + (o.ring ? `<circle class="rg" cx="${X}" cy="${Y}" r="${f1(o.R - 0.6)}"/>` : "");
  }
  for (const o of dots) {
    if (number.has(o.c.id)) s += `<text class="no2" text-anchor="middle" x="${f1(o.x)}" y="${f1(o.y - o.R - 4 < 12 ? o.y + o.R + 12 : o.y - o.R - 4)}">${number.get(o.c.id)}</text>`;
  }
  if (!mini) s += `<text x="${left}" y="${bottom + 18}">← ${report.say.disagree}</text><text text-anchor="end" x="${W}" y="${bottom + 18}">${report.say.agree} →</text><text text-anchor="middle" x="${f1(x(0.5))}" y="${bottom + (narrow ? 34 : 18)}">${report.say.split}</text>`;
  const larger = report.byImportance ? "; larger, important to more of its voters" : "";
  return `<svg viewBox="0 0 ${W} ${H}" height="${H}" role="img" aria-label="The comments of this topic: left to right, from ${report.say.disagree} to ${report.say.agree}; up, more votes${larger}">${s}</svg>`;
}

/* ---- the topics by importance and group-informed consensus ----
   measure(text, size, weight) is the width of a name; places is each topic's
   number in the list below, which stands for its name on a phone. */
export const hasScatter = (report) => report.byImportance && report.groups.length > 0 && report.topics.filter((t) => t.importance !== null).length > 2;

const EIGHT = [[1, 0], [-1, 0], [0, -1], [0, 1], [1, -1], [1, 1], [-1, -1], [-1, 1]];
const SIXTEEN = EIGHT.concat([[1, -0.5], [1, 0.5], [-1, -0.5], [-1, 0.5], [0.5, -1], [0.5, 1], [-0.5, -1], [-0.5, 1]]);
const meet = (a, b) => Math.min(a[2], b[2]) > Math.max(a[0], b[0]) && Math.min(a[3], b[3]) > Math.max(a[1], b[1]);
const step = (span, steps, most) => steps.find((s) => span / s <= most) || steps[steps.length - 1];

/* A name on one line or, where that is narrower, on two. */
function forms(name, width) {
  const words = name.split(" ");
  if (words.length < 3) return [[name]];
  let best = null;
  for (let i = 1; i < words.length; i++) {
    const two = [words.slice(0, i).join(" "), words.slice(i).join(" ")];
    const w = Math.max(...two.map(width));
    if (!best || w < best.w) best = { w, two };
  }
  return [[name], best.two];
}

export function scatter(report, W, places, measure) {
  const topics = report.topics.filter((t) => t.importance !== null);
  const small = W < 700;
  const H = small ? 500 : 720;
  const left = small ? 40 : 56;
  const right = 16;
  const top = 34;
  const foot = 48;
  const range = (f, under, over) => [Math.min(...topics.map(f)) - under, Math.max(...topics.map(f)) + over];
  const [x0, x1] = range((t) => t.consensus, 0.03, 0.03);
  const [y0, y1] = range((t) => t.importance, 0.007, 0.006);
  const x = (v) => left + ((v - x0) / (x1 - x0)) * (W - left - right);
  const y = (v) => H - foot - ((v - y0) / (y1 - y0)) * (H - foot - top);
  const f1 = (v) => v.toFixed(1);
  let s = "";
  const sy = step(y1 - y0, [0.01, 0.02, 0.05, 0.1, 0.2], 7);
  for (let k = Math.ceil(Math.max(0, y0) / sy); k * sy < y1; k++) s += `<line class="gr" x1="${left}" x2="${W - right}" y1="${f1(y(k * sy))}" y2="${f1(y(k * sy))}"/><text class="yt" text-anchor="end" x="${left - 8}" y="${f1(y(k * sy) + 4)}">${Math.round(100 * k * sy)}%</text>`;
  const sx = x1 - x0 < 0.2 ? 0.05 : 0.1;
  for (let k = Math.ceil(x0 / sx); k * sx < x1; k++) s += `<text text-anchor="middle" x="${f1(x(k * sx))}" y="${H - foot + 18}">${(k * sx).toFixed(sx < 0.1 ? 2 : 1)}</text>`;
  const inX = report.consensus >= x0 && report.consensus <= x1;
  const inY = report.importance >= y0 && report.importance <= y1;
  if (inX) s += `<line class="md" x1="${f1(x(report.consensus))}" x2="${f1(x(report.consensus))}" y1="${top}" y2="${H - foot}"/>`;
  if (inY) s += `<line class="md" x1="${left}" x2="${W - right}" y1="${f1(y(report.importance))}" y2="${f1(y(report.importance))}"/>`;
  s += `<text text-anchor="end" x="${W - right}" y="${H - 8}">more group-informed consensus →</text><text class="yt" x="${small ? 0 : left}" y="13">↑ more important: share of votes</text>`;

  const taken = [];
  const corners = small
    ? [["important and divided", left + 4, top + 10, "start"], ["important and agreed", W - right, top + 10, "end"]]
    : [["important and divided", left + 8, top + 14, "start"], ["important and agreed", W - right, top + 14, "end"], ["less important and divided", left + 8, H - foot - 10, "start"], ["less important and agreed", W - right, H - foot - 10, "end"]];
  for (const [words, cx, cy, anchor] of corners) {
    s += `<text class="qd" text-anchor="${anchor}" x="${cx}" y="${cy}">${words}</text>`;
    const w = small ? 142 : 190;
    taken.push(anchor === "end" ? [cx - w, cy - 14, cx, cy + 4] : [cx, cy - 14, cx + w, cy + 4]);
  }

  const circles = topics.map((t) => ({ t, x: x(t.consensus), y: y(t.importance), r: Math.max(small ? 5 : 5.5, Math.sqrt(t.comments.length) * (small ? 1.9 : 3.3)) }));
  // Green is consensus and nothing else. Filled: a collective statement. Empty: comments with enough consensus, no statement. Grey: none.
  const mark = (t) => (t.statement ? "st" : t.included.length ? "some" : "none");
  for (const c of circles.slice().sort((a, b) => b.r - a.r)) s += `<circle data-go="${c.t.id}" class="${mark(c.t)}" cx="${f1(c.x)}" cy="${f1(c.y)}" r="${f1(c.r)}"><title>${esc(c.t.name)}</title></circle>`;

  for (const c of circles.slice().sort((a, b) => (b.r > 25) - (a.r > 25) || a.t.place - b.t.place)) {
    const bold = Boolean(c.t.narrative);
    const size = bold ? 14 : 13;
    const width = (words) => measure(words, size, bold ? 600 : 400);
    const ways = small ? [[num(places.get(c.t.id))]] : forms(c.t.name, width);
    let put = null;
    for (const gap of small ? [2, 8, 16] : [3, 12, 24, 40, 58, 80, 105]) {
      for (const lines of ways) {
        const w = Math.max(...lines.map(width));
        const h = lines.length * (size + 2);
        for (const [dx, dy] of gap > 20 ? SIXTEEN : EIGHT) {
          const k = dx && dy ? 1 / Math.hypot(dx, dy) : 1;
          const px = c.x + dx * k * (c.r + gap);
          const py = c.y + dy * k * (c.r + gap);
          const bx = dx > 0 ? px : dx < 0 ? px - w : px - w / 2;
          const by = dy > 0 ? py : dy < 0 ? py - h : py - h / 2;
          const box = [bx - 2, by - 1, bx + w + 2, by + h + 1];
          if (box[0] < left || box[2] > W - 2 || box[1] < top - 16 || box[3] > H - foot) continue;
          if (taken.some((o) => meet(o, box))) continue;
          const onCircle = (o) => Math.hypot(Math.max(box[0] - o.x, 0, o.x - box[2]), Math.max(box[1] - o.y, 0, o.y - box[3])) < o.r + (o === c ? 0 : 1);
          if (circles.some(onCircle)) continue;
          put = { lines, gap, px, py, y: by, box, x: dx > 0 ? bx : dx < 0 ? bx + w : bx + w / 2, anchor: dx > 0 ? "start" : dx < 0 ? "end" : "middle" };
          break;
        }
        if (put) break;
      }
      if (put) break;
    }
    if (!put) continue; // no room: its name is on the circle's title and in the list below
    taken.push(put.box);
    if (put.gap > (small ? 2 : 3)) {
      const d = Math.hypot(put.px - c.x, put.py - c.y);
      s += `<line class="ld" x1="${f1(c.x + ((put.px - c.x) * c.r) / d)}" y1="${f1(c.y + ((put.py - c.y) * c.r) / d)}" x2="${f1(put.px)}" y2="${f1(put.py)}"/>`;
    }
    const lines = put.lines.map((l, i) => `<tspan x="${f1(put.x)}" y="${f1(put.y + (i + 1) * (size + 2) - 4)}">${esc(l)}</tspan>`).join("");
    s += `<text class="tn${bold ? " full" : ""}" data-go="${c.t.id}" text-anchor="${put.anchor}">${lines}</text>`;
  }
  return `<svg viewBox="0 0 ${W} ${H}" height="${H}" role="img" aria-label="Topics by importance and group-informed consensus">${s}</svg>`;
}

/* ---- where a topic's comments sit among all of them, placed by their wording ---- */
export function locator(report, topic, places) {
  const all = report.comments.filter((c) => places.has(c.id)).map((c) => [c, ...places.get(c.id)]);
  if (!all.length || !topic.comments.some((c) => places.has(c.id))) return "";
  const xs = all.map((p) => p[1]);
  const ys = all.map((p) => p[2]);
  const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
  const W = 200;
  const k = (W - 8) / Math.max(x1 - x0, (y1 - y0) / 2, 1e-9);
  const H = Math.ceil((y1 - y0) * k + 8);
  const own = new Set(topic.comments);
  const at = (p, cls, r) => `<circle class="${cls}" cx="${(4 + (p[1] - x0) * k).toFixed(1)}" cy="${(4 + (y1 - p[2]) * k).toFixed(1)}" r="${r}"/>`;
  return `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Where the comments of this topic sit on the map of all comments">${all.map((p) => at(p, "all", 1.5)).join("")}${all.filter((p) => own.has(p[0])).map((p) => at(p, "in", 2.4)).join("")}</svg>`;
}
