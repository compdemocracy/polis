/* How the groups differ: what each group's votes say, in words where they are
   written, then the comments the math chose as most representative, with where
   each group stands on each. With fewer than two groups, or with neither of
   these, there is no such section. */
import { picture } from "./marks.js";
import { status } from "./report.js";
import { votesLegend, words } from "./parts.js";
import { capital, esc, num, spelled } from "./words.js";

/* Where each group's letter stands on a lane W wide: at its share of agree, and
   beside one another where they would lie on one another, never past an end. */
const LETTER = 18;
export function lettersAt(shares, W) {
  const near = Math.max(LETTER, 0.075 * W);
  const place = (items) => {
    const half = ((items.length - 1) * LETTER) / 2;
    const mid = items.reduce((a, p) => a + p.x, 0) / items.length;
    const at = Math.max(half, Math.min(W - half, mid));
    return { items, from: at - half, to: at + half };
  };
  const runs = [];
  for (const p of shares.map((s, i) => ({ i, x: s * W })).sort((a, b) => a.x - b.x)) {
    let run = place([p]);
    while (runs.length && run.from - runs[runs.length - 1].to < near) run = place([...runs.pop().items, ...run.items]);
    runs.push(run);
  }
  return runs.flatMap((run) => run.items.map((p, j) => ({ i: p.i, x: run.from + j * LETTER })));
}
export function lane(report, c, W) {
  const letters = lettersAt(c.share, W).map((p) => `<b class="ab" style="left:${p.x.toFixed(1)}px">${esc(report.groups[p.i].label)}</b>`);
  const lo = 100 * Math.min(...c.share);
  const hi = 100 * Math.max(...c.share);
  return `<i class="half"></i><i class="ln" style="left:${lo.toFixed(1)}%;width:${(hi - lo).toFixed(1)}%"></i>${letters.join("")}`;
}

function rung(report, c) {
  const each = c.g.map((v, i) => [esc(report.groups[i].label), v]);
  const said = `${esc(c.text)} ${each.map(([l, v]) => `Group ${l}: ${v[0]} agree, ${v[1]} disagree, ${v[2]} pass.`).join(" ")} ${report.byImportance ? `${c.important} of ${c.voters} voters said important. ` : ""}${capital(status(report, c))}. Show the votes.`;
  const important = report.byImportance ? `<span class="im"><b>${num(c.important)}</b> of ${num(c.voters)}</span>` : "";
  return `<li class="lr big"><button type="button" class="lb" data-comment="${c.id}" aria-expanded="false" aria-label="${said}"><span class="tx">${esc(c.text)}</span><span class="pic" data-picture="${c.id}">${picture(report, c, "rows")}</span><span class="lane" data-lane="${c.id}"></span>${important}</button></li>`;
}

function ladder(report, comments) {
  const important = report.byImportance ? '<span class="im">said important</span>' : "";
  const head = `<div class="lh" aria-hidden="true"><span></span><span class="ax3"><i>← disagree</i><i class="mid">split</i><i>agree →</i></span>${important}</div>`;
  return `<div class="ladder${report.byImportance ? "" : " noimp"}">${head}<ol>${comments.map((c) => rung(report, c)).join("")}</ol></div>`;
}

/* ---- the key before the group cards, and each group card's own row ----
   One comment's group voting mini graphic at its own size, with each group's letter
   joined by a thin line to its row; and beside a group card's name, the mini
   graphic's outline with that group's own row dark and the others pale. */
const WIDTH = 34;
const HEIGHT = 14;
function lanes(count, most) {
  const h = Math.min(most, (HEIGHT - (count - 1)) / count);
  const top = (HEIGHT - (count * h + (count - 1))) / 2;
  return { h, y: (i) => top + i * (h + 1) };
}
function agreeShare(v) {
  const t = v[0] + v[1];
  return t ? v[0] / t : null;
}
/* [x, y] of each group's mark, or null where it has no agree or disagree. */
function targets(c, kind) {
  const n = c.g.length;
  if (kind === "rows") {
    const L = lanes(n, 7);
    return c.g.map((v, i) => (agreeShare(v) === null ? null : [1, L.y(i) + L.h / 2]));
  }
  if (kind === "lanes") {
    const L2 = lanes(n, 6);
    return c.g.map((v, i) => [2, L2.y(i) + L2.h / 2]);
  }
  // pile: blocks at their share of agree, stacking where they meet
  const wd = 5;
  const pad = wd / 2 + 0.5;
  const x = (v) => pad + v * (WIDTH - 2 * pad);
  const base = HEIGHT - 1.5;
  const h = Math.min(4, (base - 1) / n);
  const put = [];
  const out = c.g.map(() => null);
  c.g
    .map((v, i) => {
      const s = agreeShare(v);
      return s === null ? null : [x(s), i];
    })
    .filter(Boolean)
    .sort((a, b) => a[0] - b[0])
    .forEach((p) => {
      const under = put.filter((q) => Math.abs(q - p[0]) < wd + 0.5).length;
      put.push(p[0]);
      out[p[1]] = [p[0], base - 0.5 - (under + 1) * h + 1 + (h - 1) / 2];
    });
  return out;
}

/* The small graphic at its own size, with each group's letter once, beside it. */
export function callout(report, c, kind) {
  const pic = picture(report, c, kind);
  const n = report.groups.length;
  const STEP = 18;
  const at = targets(c, kind);
  if (kind !== "pile") {
    const H = Math.max(n * STEP, HEIGHT) + 4;
    const X0 = 70;
    const Y0 = (H - HEIGHT) / 2;
    let o = "";
    report.groups.forEach((g, i) => {
      const ly = 2 + STEP * i + STEP / 2;
      o += '<text x="0" y="' + (ly + 4.5).toFixed(1) + '">' + esc(g.label) + "</text>";
      if (at[i]) o += '<path class="ldr" d="M16 ' + ly.toFixed(1) + " C 40 " + ly.toFixed(1) + " 44 " + (Y0 + at[i][1]).toFixed(2) + " " + (X0 + at[i][0] - 1).toFixed(1) + " " + (Y0 + at[i][1]).toFixed(2) + '"/>';
    });
    return '<svg class="callout" width="' + (X0 + WIDTH + 2) + '" height="' + H + '" viewBox="0 0 ' + (X0 + WIDTH + 2) + " " + H + '" role="img" aria-label="' + report.groups.map((g) => "Group " + esc(g.label)).join(", ") + '">' + o + pic.replace('<svg class="mg', '<svg x="' + X0 + '" y="' + Y0.toFixed(2) + '" class="mg') + "</svg>";
  }
  // Pile: the letters under it, in the order the blocks stand, each led up to its block.
  const placed = report.groups
    .map((g, i) => [i, at[i]])
    .filter((p) => p[1])
    .sort((a, b) => a[1][0] - b[1][0]);
  const LET = 16;
  const Wd = Math.max(WIDTH, placed.length * LET) + 8;
  const X1 = (Wd - WIDTH) / 2;
  const from = (Wd - placed.length * LET) / 2;
  const H2 = HEIGHT + 44;
  let o2 = "";
  placed.forEach((p, j) => {
    const lx = from + j * LET + LET / 2;
    o2 += '<text x="' + lx.toFixed(1) + '" y="' + (H2 - 3) + '" text-anchor="middle">' + esc(report.groups[p[0]].label) + "</text>";
    o2 += '<path class="ldr" d="M' + lx.toFixed(1) + " " + (H2 - 16) + " L " + (X1 + p[1][0]).toFixed(2) + " " + (HEIGHT + 2).toFixed(1) + '"/>';
  });
  return '<svg class="callout" width="' + Wd + '" height="' + H2 + '" viewBox="0 0 ' + Wd + " " + H2 + '" role="img" aria-label="' + placed.map((p) => "Group " + esc(report.groups[p[0]].label)).join(", ") + '">' + o2 + pic.replace('<svg class="mg', '<svg x="' + X1.toFixed(2) + '" y="0" class="mg') + "</svg>";
}

/* A group's own place in the small graphic, the others pale: at the graphic's own size. */
export function ownMark(report, i, kind) {
  const n = report.groups.length;
  let o = "";
  if (kind === "rows") {
    const L = lanes(n, 7);
    for (let j = 0; j < n; j++) o += '<rect class="' + (j === i ? "own" : "oth") + '" x="1" y="' + L.y(j).toFixed(2) + '" width="32" height="' + L.h.toFixed(2) + '"/>';
  } else if (kind === "lanes") {
    const L2 = lanes(n, 6);
    for (let k = 0; k < n; k++) o += '<rect class="' + (k === i ? "own" : "oth") + '" x="2" y="' + L2.y(k).toFixed(2) + '" width="30" height="' + L2.h.toFixed(2) + '"/>';
  } else return "";
  return '<svg class="mg own-mark" width="34" height="14" viewBox="0 0 34 14" aria-hidden="true">' + o + "</svg>";
}

/* The key: the example comment's mini graphic, its group letters joined to their rows. The chooser redraws it. */
const keyBlock = (report, c) => (c ? `<figure class="key1"><div class="call" data-key="${c.id}">${callout(report, c, "rows")}</div><figcaption>${esc(c.text)}</figcaption></figure>` : "");

const SPACE = String.fromCharCode(160); // one that does not break, so "Group A" stays on one line

/* `example` is the comment important to the most people (where nobody could say, the one most voted on), drawn as the key. */
export function groupsSection(report, example) {
  if (report.groups.length < 2) return "";
  const lists = report.groups.map((g) => g.representative.filter((id) => report.byId.has(id)));
  const chosen = [...new Set(lists.flat())].map((id) => report.byId.get(id)).sort((a, b) => b.distance - a.distance);
  const text = new Map((report.difference ? report.difference.groups : []).map((g) => [g.group, g.sentences]));
  const written = [...text.values()].some((s) => s.length);
  if (!written && !chosen.length) return "";

  const cited = (s) => ({ clauses: s.clauses.map((c) => ({ text: c.text.replace(/\bGroup ([A-Z])\b/g, "Group" + SPACE + "$1"), citations: c.claims.map((claim) => claim.comment) })) });
  const groupCard = (g, i) => {
    const sentences = text.get(g.label) || [];
    const said = sentences.length ? words(report, sentences.map(cited)) + votesLegend() : "";
    return `<article class="card gc"><header><h3>Group ${esc(g.label)} <span class="own-at" data-own="${i}">${ownMark(report, i, "rows")}</span></h3><p class="label">${num(g.members)} of the ${num(report.grouped)} people in a group</p></header>${said}</article>`;
  };

  const shared = chosen.filter((c) => lists.every((l) => l.includes(c.id)));
  const onAll = !shared.length ? "" : ` ${capital(spelled(shared.length))} ${shared.length === 1 ? "is" : "are"} on every group’s list${shared.every((c) => c.stand === "opposed") ? `, because the groups stand on opposite sides of ${shared.length === 1 ? "it" : "them"}` : ""}.`;
  return (
    `<section id="differ"><h2>How the ${spelled(report.groups.length)} groups differ</h2>` +
    keyBlock(report, example) +
    (written ? `<div class="gs">${report.groups.map(groupCard).join("")}</div>` : "") +
    (chosen.length
      ? `<figure class="plate fig"><figcaption>The comments most representative of the groups</figcaption><p class="sub">Polis’s math chooses them: for each group, the comments it voted on most unlike everyone else.${onAll}</p>${ladder(report, chosen)}</figure>`
      : "") +
    "</section>"
  );
}
