/*
 * The marks of the page, each a function from a comment's counts to markup, for
 * any number of groups: the small picture after a sentence, the dot that is a
 * comment on every chart, and the vote bars.
 */
import { status } from "./report.js";
import { esc, num, plural } from "./words.js";

const WIDTH = 34;
const HEIGHT = 14;
const r2 = (v) => String(Math.round(v * 100) / 100);
const r3 = (v) => String(Math.round(v * 1000) / 1000);
const line = (cls, x1, y1, x2, y2) => `<line class="${cls}" x1="${r2(x1)}" y1="${r2(y1)}" x2="${r2(x2)}" y2="${r2(y2)}"/>`;
const rect = (cls, x, y, w, h) => `<rect class="${cls}" x="${r2(x)}" y="${r2(y)}" width="${r2(Math.max(0, w))}" height="${r2(h)}"/>`;
const svg = (name, inner) => `<svg class="mg mg-${name}" width="${WIDTH}" height="${HEIGHT}" viewBox="0 0 ${WIDTH} ${HEIGHT}" aria-hidden="true">${inner.join("")}</svg>`;
const scale = (pad) => (v) => pad + v * (WIDTH - 2 * pad);
function lanes(count, most) {
  const h = Math.min(most, (HEIGHT - (count - 1)) / count);
  const top = (HEIGHT - (count * h + (count - 1))) / 2;
  return { h, y: (i) => top + i * (h + 1) };
}

/* The share of agree below which a Beta(agree + 1, disagree + 1) has p of itself. */
function betaQuantile(p, a, b) {
  const logGamma = (x) => {
    const c = [76.18009172947146, -86.50532032941677, 24.01409824083091, -1.231739572450155, 0.001208650973866179, -0.000005395239384953];
    const t = x + 5.5 - (x + 0.5) * Math.log(x + 5.5);
    return Math.log((2.5066282746310005 * c.reduce((s, v, i) => s + v / (x + i + 1), 1.000000000190015)) / x) - t;
  };
  const fraction = (a, b, x) => {
    const least = (v) => (Math.abs(v) < 1e-30 ? 1e-30 : v);
    let c = 1;
    let d = 1 / least(1 - ((a + b) * x) / (a + 1));
    let h = d;
    for (let m = 1; m < 300; m++) {
      const steps = [(m * (b - m) * x) / ((a + 2 * m - 1) * (a + 2 * m)), (-(a + m) * (a + b + m) * x) / ((a + 2 * m) * (a + 2 * m + 1))];
      for (const s of steps) {
        d = 1 / least(1 + s * d);
        c = least(1 + s / c);
        h *= d * c;
      }
      if (Math.abs(d * c - 1) < 1e-12) break;
    }
    return h;
  };
  const below = (x) => {
    const front = Math.exp(logGamma(a + b) - logGamma(a) - logGamma(b) + a * Math.log(x) + b * Math.log(1 - x));
    return x < (a + 1) / (a + b + 2) ? (front * fraction(a, b, x)) / a : 1 - (front * fraction(b, a, 1 - x)) / b;
  };
  let lo = 0;
  let hi = 1;
  for (let i = 0; i < 40; i++) {
    const mid = (lo + hi) / 2;
    if (below(mid) < p) lo = mid;
    else hi = mid;
  }
  return (lo + hi) / 2;
}
export const interval = (agree, disagree, tail) => [betaQuantile(tail, agree + 1, disagree + 1), betaQuantile(1 - tail, agree + 1, disagree + 1)];

/* The picture of one comment's votes, in three drawings. */
function agreeShare([agree, disagree]) {
  const total = agree + disagree;
  return total ? agree / total : null;
}

const PICTURES = {
  // One row for each group: agree from the left, disagree from the right, meeting at the share of agree.
  rows(c) {
    const L = lanes(c.g.length, 7);
    const x = scale(1);
    const o = c.g.map((votes, i) => {
      const share = agreeShare(votes);
      if (share === null) return "";
      const split = x(share);
      const agree = votes[0] ? rect("agr", x(0), L.y(i), split - x(0), L.h) : "";
      const disagree = votes[1] ? rect("dis", split, L.y(i), x(1) - split, L.h) : "";
      return agree + disagree;
    });
    return svg("rows", o);
  },
  // One lane for each group: a tick at its share of agree, on the band of its interval.
  lanes(c, tail) {
    const L = lanes(c.g.length, 6);
    const x = scale(2);
    const under = c.g.map((v, i) => {
      const [lo, hi] = interval(v[0], v[1], tail);
      const y = L.y(i) + L.h / 2;
      return line("guide", x(0), y, x(1), y) + rect("band", x(lo), L.y(i), Math.max(1, x(hi) - x(lo)), L.h);
    });
    const ticks = c.g.map((votes, i) => {
      const share = agreeShare(votes);
      return share === null ? "" : rect("ink", x(share) - 1.5, L.y(i), 3, L.h);
    });
    return svg("lanes", [...under, line("trk", x(0.5), 0, x(0.5), HEIGHT), ...ticks]);
  },
  // One block for each group at its share of agree; groups that stand together stack.
  pile(c) {
    const w = 5;
    const x = scale(w / 2 + 0.5);
    const base = HEIGHT - 1.5;
    const h = Math.min(4, (base - 1) / c.g.length);
    const put = [];
    const blocks = c.g
      .flatMap((votes, i) => {
        const share = agreeShare(votes);
        return share === null ? [] : [[x(share), i]];
      })
      .sort((a, b) => a[0] - b[0])
      .map(([px, i]) => {
        const under = put.filter((q) => Math.abs(q - px) < w + 0.5).length;
        put.push(px);
        return rect("ink", px - w / 2, base - 0.5 - (under + 1) * h + 1, w, h - 1);
      });
    return svg("pile", [line("trk", x(0), base, x(1), base), line("trk", x(0.5), base, x(0.5), base + 1.5), ...blocks]);
  },
};
export const DRAWINGS = [
  ["rows", "Rows"],
  ["lanes", "Lanes"],
  ["pile", "Pile"],
];
export const picture = (report, c, drawing) => (c.g.length ? PICTURES[drawing](c, report.rule.side_tail) : "");

/* A mark of the votes legend ("a" agree, "d" disagree) in a drawing: in Rows its colour;
   in the others, that drawing of a comment one group all agreed with, or all disagreed with. */
export function voteMark(report, which, drawing) {
  if (drawing === "rows") return `<i class="sw ${which}" data-vote="${which}"></i>`;
  const votes = which === "a" ? [100, 0, 0, 100] : [0, 100, 0, 100];
  return `<span class="vm" data-vote="${which}">${PICTURES[drawing]({ g: [votes] }, report.rule.side_tail)}</span>`;
}

/* After a sentence and in a list: the picture, as the button that opens the comment. */
export const pictureButton = (report, c, drawing = "rows") =>
  `<button type="button" class="ev-b" data-comment="${c.id}" aria-expanded="false" aria-label="Comment ${c.id}${report.groups.length ? ": " + status(report, c) : ""}. Show it and its votes.">${picture(report, c, drawing) || "votes"}</button>`;

/* A comment is one symbol on the whole page. Green: enough consensus on agreeing.
   A cross: enough on disagreeing. Dark: not enough. Empty: too few votes. */
export function dot(kind, x, y, r, attributes = "") {
  const d = r * 0.46;
  const cross = kind === "no" ? `<path class="xx" d="M${(x - d).toFixed(2)} ${(y - d).toFixed(2)}l${(2 * d).toFixed(2)} ${(2 * d).toFixed(2)}m0 ${(-2 * d).toFixed(2)}l${(-2 * d).toFixed(2)} ${(2 * d).toFixed(2)}"/>` : "";
  return `<circle class="pt2 ${kind}" cx="${x}" cy="${y}" r="${(+r).toFixed(2)}"${attributes}/>${cross}`;
}
export const dotMark = (kind, ring) =>
  `<svg class="pm" width="17" height="17" viewBox="0 0 17 17" aria-hidden="true">${dot(kind, 8.5, 8.5, ring ? 4.6 : 5)}${ring ? '<circle class="rg" cx="8.5" cy="8.5" r="7.2"/>' : ""}</svg>`;

/* The vote bar, twice: above, the whole group, with those who did not see the
   comment left empty; below, the votes of those who did, across the full width;
   between them the coloured part of the upper bar fanning out into the lower. */
function fan([agree, disagree, pass, voted], people, who, votesOnly) {
  const members = Math.max(people, voted);
  const unseen = members - voted;
  const part = (cls, v, total) => (v ? `<span class="${cls}" style="flex-basis:${r3((100 * v) / total)}%"></span>` : "");
  const bar = (total, rest) => part("a", agree, total) + part("d", disagree, total) + part("p", pass, total) + part("u", rest, total);
  const said = `${who}: ${agree} agree, ${disagree} disagree, ${pass} pass, ${unseen} did not ${votesOnly ? "vote on" : "see"} it, of ${members}.`;
  let lower = '<span class="fanw"></span><span class="bar none"></span>';
  let caption = votesOnly ? "no votes" : "none saw it";
  if (voted) {
    // Each colour has its own ground, from where the one before it ends (0.6 px under its edge, so no gap opens).
    const colours = [
      ["p", (agree + disagree) / voted, 1, pass],
      ["d", agree / voted, (agree + disagree) / voted, disagree],
      ["a", 0, agree / voted, agree],
    ];
    const ground = colours
      .filter((k) => k[3])
      .map(([cls, from, to]) => {
        const under = from > 0 ? " - 0.6px" : " - 0px";
        return `<i class="${cls}" style="clip-path:polygon(calc(var(--t)*${r3(from)}${under}) 0,calc(var(--t)*${r3(to)}) 0,${r3(100 * to)}% 100%,calc(${r3(100 * from)}%${under}) 100%)"></i>`;
      })
      .join("");
    lower = `<span class="fanw" style="--t:max(${r3((100 * voted) / members)}%,2px)">${ground}</span><span class="bar foot">${bar(voted, 0)}</span>`;
    caption = voted < 20 ? `${agree} of ${voted} agree` : `${Math.round((100 * agree) / voted)}% of ${num(voted)} agree`;
  }
  return `<span class="fan" role="img" aria-label="${esc(said)}"><span class="bar">${bar(members, unseen)}</span>${lower}<span class="cap">${caption}</span></span>`;
}

/* `tag` is "span" where the bars stand inside a button: a row of the comments most representative of the groups, opened. */
export function bars(report, c, tag = "div", { votesOnly = false } = {}) {
  const column = (who, people, votes) => `<${tag}><span class="gl">${who}<span> ${num(people)}</span></span>${fan(votes, people, who, votesOnly)}</${tag}>`;
  const groups = report.groups.map((g, i) => column(`Group ${esc(g.label)}`, g.members, c.g[i]));
  if (!groups.length) groups.push(column("Everyone", report.people, c.all));
  if (groups.length > 1) groups.unshift(column("All groups", report.grouped, [0, 1, 2, 3].map((j) => c.g.reduce((a, v) => a + v[j], 0))));
  return `<${tag} class="bars${groups.length > 3 ? " many" : ""}" style="--cols:${groups.length}">${groups.join("")}</${tag}>`;
}

/* Where a comment stands and how many said important; never its id.
   `withStatus: false` leaves out where it stands. */
export function meta(report, c, { withStatus = true } = {}) {
  const important = !report.byImportance ? "" : c.important ? `<span class="imp">important to ${num(c.important)} of ${plural(c.voters, "voter")}</span>` : '<span class="dim">important to nobody who voted</span>';
  const where = withStatus && report.groups.length ? `<span class="km-t">${dotMark(c.kind)}${status(report, c)}</span>` : "";
  const parts = where + important;
  return parts ? `<p class="meta">${parts}</p>` : "";
}

/* A comment opened in place: its text, where it stands (unless `withStatus` is false) and its votes. */
export const evidence = (report, c, withStatus = true) => `<p class="ev-t">${esc(c.text)}</p>${meta(report, c, { withStatus })}${bars(report, c)}`;
/* A comment as a row of a list, with its place on the chart above it, if it has one. */
export const commentRow = (report, c, label = "") => `<li class="cr"><span class="cn">${label}</span><div class="cb"><p class="ct">${esc(c.text)}</p>${meta(report, c)}</div>${bars(report, c)}</li>`;
export const commentRows = (report, list, numbered) => `<ol class="crs">${list.map((c, i) => commentRow(report, c, numbered ? String(i + 1) : "")).join("")}</ol>`;
