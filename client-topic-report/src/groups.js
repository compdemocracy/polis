/* How the groups differ: what each group's votes say, in words where they are
   written, then the comments the math chose as most representative, with where
   each group stands on each. With fewer than two groups, or with neither words
   nor such comments, there is no such section. */
import { status } from "./report.js";
import { votesLegend, words } from "./parts.js";
import { capital, esc, num, plural, spelled } from "./words.js";

const apart = (c) => (c.stand === "opposed" ? "op" : c.stand === "few" ? "few" : "near");
const NEAR = { op: "clearly on opposite sides", near: "not clearly", few: "too few votes to say" };

/* A group's letter at its share of agree. Letters that would lie on one another stand side by side at their middle. */
function lane(report, c) {
  const places = c.share.map((s, i) => ({ label: esc(report.groups[i].label), at: 100 * s })).sort((a, b) => a.at - b.at);
  const runs = [];
  for (const p of places) {
    const run = runs[runs.length - 1];
    if (run && p.at - run[run.length - 1].at < 7.5) run.push(p);
    else runs.push([p]);
  }
  const letters = runs
    .map((run) => {
      const mid = run.reduce((a, p) => a + p.at, 0) / run.length;
      return run.map((p, j) => `<b class="ab" style="left:${mid.toFixed(1)}%;margin-left:${(j - (run.length - 1) / 2) * 18 - 9}px">${p.label}</b>`).join("");
    })
    .join("");
  const lo = places[0].at;
  const hi = places[places.length - 1].at;
  return `<span class="lane ${apart(c)}"><i class="half"></i><i class="ln" style="left:${lo.toFixed(1)}%;width:${(hi - lo).toFixed(1)}%"></i>${letters}</span>`;
}

function rung(report, c) {
  const each = c.g.map((v, i) => [esc(report.groups[i].label), v]);
  const counts = each.map(([l, v]) => `<span><b>${l}</b> ${num(v[0])} agree, ${num(v[1])} disagree<span class="ps2">, ${num(v[2])} pass</span></span>`).join("");
  const said = `${esc(c.text)} ${each.map(([l, v]) => `Group ${l}: ${v[0]} agree, ${v[1]} disagree, ${v[2]} pass.`).join(" ")} ${report.byImportance ? `${c.important} of ${c.voters} voters said important. ` : ""}${capital(status(report, c))}. Show the votes.`;
  const important = report.byImportance ? `<span class="im">${num(c.important)} of ${num(c.voters)}</span>` : "";
  return `<li class="lr big"><button type="button" class="lb" data-comment="${c.id}" aria-expanded="false" aria-label="${said}"><span class="tx">${esc(c.text)}</span><span class="cnt">${counts}</span>${lane(report, c)}${important}</button></li>`;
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

  const most = Math.max(...lists.map((l) => l.length));
  const shared = chosen.filter((c) => lists.every((l) => l.includes(c.id)));
  const onAll = !shared.length ? "" : ` ${capital(spelled(shared.length))} ${shared.length === 1 ? "is" : "are"} on every group’s list${shared.every((c) => c.stand === "opposed") ? `, because the groups stand on opposite sides of ${shared.length === 1 ? "it" : "them"}` : ""}.`;
  const agreed = report.comments.filter((c) => c.stand === "agree").length;
  const statements = report.statements.length ? ' <a href="#statements">The collective statements</a> are about those.' : "";
  return (
    '<section id="differ"><h2>How the groups differ</h2><p class="intro">People are in a group because of how they voted, and nothing else.</p>' +
    (written ? `<div class="gs">${report.groups.map(groupCard).join("")}</div>` : "") +
    (chosen.length
      ? `<figure class="plate fig"><figcaption>The comments most representative of the groups</figcaption><p class="sub">Polis’s math chooses up to ${spelled(most)} for each group: the comments it voted on most unlike everyone else.${onAll}</p>${ladder(report, chosen)}</figure>`
      : "") +
    (agreed ? `<p class="after">On ${num(agreed)} of the ${plural(report.comments.length, "comment")}, all groups agree.${statements}</p>` : "") +
    "</section>"
  );
}
