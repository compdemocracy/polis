/* How the groups differ: what each group's votes say, in words where they are
   written, then the comments the math chose as most representative, with where
   each group stands on each. With fewer than two groups, or with neither words
   nor such comments, there is no such section. */
import { status } from "./report.js";
import { votesLegend, words } from "./parts.js";
import { capital, esc, num, plural, spelled } from "./words.js";

const apart = (c) => (c.stand === "opposed" ? "op" : c.stand === "few" ? "few" : "near");
const NEAR = { op: "clearly on opposite sides", near: "not clearly", few: "too few votes to say" };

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
  const counts = each.map(([l, v]) => `<span><b>${l}</b> ${num(v[0])} agree, ${num(v[1])} disagree<span class="ps2">, ${num(v[2])} pass</span></span>`).join("");
  const said = `${esc(c.text)} ${each.map(([l, v]) => `Group ${l}: ${v[0]} agree, ${v[1]} disagree, ${v[2]} pass.`).join(" ")} ${report.byImportance ? `${c.important} of ${c.voters} voters said important. ` : ""}${capital(status(report, c))}. Show the votes.`;
  const important = report.byImportance ? `<span class="im">${num(c.important)} of ${num(c.voters)}</span>` : "";
  return `<li class="lr big"><button type="button" class="lb" data-comment="${c.id}" aria-expanded="false" aria-label="${said}"><span class="tx">${esc(c.text)}</span><span class="cnt">${counts}</span><span class="lane ${apart(c)}" data-lane="${c.id}"></span>${important}</button></li>`;
}

function ladder(report, comments) {
  const important = report.byImportance ? '<span class="im">said important</span>' : "";
  const head = `<div class="lh" aria-hidden="true"><span></span><span class="ax3"><i>← disagree</i><i>agree →</i></span>${important}</div>`;
  const dash = (k) => (comments.some((c) => apart(c) === k) ? `<li><span class="lk ${k}"><i class="ln"></i></span>${NEAR[k]}</li>` : "");
  const letters = report.groups.map((g) => `<b class="ab">${esc(g.label)}</b>`).join("");
  return (
    `<div class="ladder${report.byImportance ? "" : " noimp"}">${head}<ol>${comments.map((c) => rung(report, c)).join("")}</ol></div>` +
    `<ul class="lg ll"><li>${letters}where each group stands: its agrees, as a share of its agrees and disagrees</li>${dash("op")}${dash("near")}${dash("few")}${report.byImportance ? '<li class="imp">said important: of the people who voted on it</li>' : ""}</ul>`
  );
}

const SPACE = String.fromCharCode(160); // one that does not break, so "Group A" stays on one line

export function groupsSection(report) {
  if (report.groups.length < 2) return "";
  const lists = report.groups.map((g) => g.representative.filter((id) => report.byId.has(id)));
  const chosen = [...new Set(lists.flat())].map((id) => report.byId.get(id)).sort((a, b) => b.distance - a.distance);
  const text = new Map((report.difference ? report.difference.groups : []).map((g) => [g.group, g.sentences]));
  const written = [...text.values()].some((s) => s.length);
  if (!written && !chosen.length) return "";

  const cited = (s) => ({ clauses: s.clauses.map((c) => ({ text: c.text.replace(/\bGroup ([A-Z])\b/g, "Group" + SPACE + "$1"), citations: c.claims.map((claim) => claim.comment) })) });
  const above = `<li>${report.groups.map((g) => "Group " + esc(g.label)).join(" above ")}</li>`;
  const groupCard = (g) => {
    const sentences = text.get(g.label) || [];
    const said = sentences.length ? words(report, sentences.map(cited)) + votesLegend(above) : "";
    return `<article class="card gc"><header><h3>Group ${esc(g.label)}</h3><p class="label">${num(g.members)} of the ${num(report.grouped)} people in a group</p></header>${said}</article>`;
  };

  const shared = chosen.filter((c) => lists.every((l) => l.includes(c.id)));
  const onAll = !shared.length ? "" : ` ${capital(spelled(shared.length))} ${shared.length === 1 ? "is" : "are"} on every group’s list${shared.every((c) => c.stand === "opposed") ? `, because the groups stand on opposite sides of ${shared.length === 1 ? "it" : "them"}` : ""}.`;
  const agreed = report.comments.filter((c) => c.stand === "agree").length;
  // Said only where it is so: a statement can also rest on a comment all groups disagree with.
  const about = report.statements.length && report.statements.every((t) => t.cites.every((id) => report.byId.get(id).stand === "agree"));
  const statements = about ? ' <a href="#statements">The collective statements</a> are about those.' : "";
  return (
    '<section id="differ"><h2>How the groups differ</h2><p class="intro">People are in a group because of how they voted, and nothing else.</p>' +
    (written ? `<div class="gs">${report.groups.map(groupCard).join("")}</div>` : "") +
    (chosen.length
      ? `<figure class="plate fig"><figcaption>The comments most representative of the groups</figcaption><p class="sub">Polis’s math chooses them: for each group, the comments it voted on most unlike everyone else.${onAll}</p>${ladder(report, chosen)}</figure>`
      : "") +
    (agreed ? `<p class="after">On ${num(agreed)} of the ${plural(report.comments.length, "comment")}, all groups agree.${statements}</p>` : "") +
    "</section>"
  );
}
