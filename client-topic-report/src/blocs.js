import { esc, num } from "./words.js";
import { freshnessNotice } from "./freshness.js";
const pct = (value) => `${Math.round(value * 100)}%`;
const date = (value) => Number.isFinite(new Date(value).getTime()) ? new Date(value).toISOString().replace("T", " ").replace(/\.\d{3}Z$/, " UTC") : "unavailable";
const groupName = (doc, id) => id === null ? "Ungrouped" : `Group ${doc.groups.find((g) => g.id === id)?.label || id}`;
const rank = { consistent_for: 0, mixed: 1, consistent_against: 2, too_few: 3 };
export function people(doc, selected) {
  return [...doc.drawing].sort((a, b) => (a.group === null) - (b.group === null) || (a.group ?? 0) - (b.group ?? 0) || (rank[a.classes[selected]] ?? 3) - (rank[b.classes[selected]] ?? 3) || a.index - b.index);
}
// The outline encloses the drawn members of a captured group; it does not fit new groups.
function hull(points) {
  const sorted = points.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const cross = (a, b, c) => (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
  const half = (rows) => {
    const edge = [];
    for (const p of rows) {
      while (edge.length > 1 && cross(edge.at(-2), edge.at(-1), p) <= 0) edge.pop();
      edge.push(p);
    }
    return edge.slice(0, -1);
  };
  return [...half(sorted), ...half([...sorted].reverse())];
}
function svg(points, label, choice = () => "ground", groups = []) {
  const drawable = points.filter((p) => p.position?.length === 2 && p.position.every(Number.isFinite));
  if (!drawable.length) return '<p class="empty-map">No drawable map in this capture.</p>';
  const xs = drawable.map((p) => p.position[0]), ys = drawable.map((p) => p.position[1]);
  const minX = Math.min(...xs), minY = Math.min(...ys), dx = Math.max(...xs) - minX || 1, dy = Math.max(...ys) - minY || 1;
  const placed = drawable.map((p) => ({ p, x: 24 + (p.position[0] - minX) / dx * 352, y: 24 + (p.position[1] - minY) / dy * 232 }));
  const context = groups.map((g) => {
    const members = placed.filter(({ p }) => p.group === g.id);
    if (!members.length) return { outline: "", label: "" };
    const edge = hull(members.flatMap(({ x, y }) => [[x-8,y-8],[x+8,y-8],[x+8,y+8],[x-8,y+8]]));
    const x = members.reduce((sum, p) => sum + p.x, 0) / members.length;
    const y = members.reduce((sum, p) => sum + p.y, 0) / members.length;
    return {
      outline: `<polygon class="group-outline" points="${edge.map((p) => p.map((n) => n.toFixed(2)).join(",")).join(" ")}"/>`,
      label: `<text class="group-label" x="${x.toFixed(2)}" y="${y.toFixed(2)}">${esc(g.label || g.id)}</text>`,
    };
  });
  const dots = placed.map(({ p, x, y }) => {
    const kind = choice(p);
    if (kind === "missing") return `<path class="missing" d="M${(x-2.7).toFixed(2)} ${y.toFixed(2)}h5.4"/>`;
    return `<circle class="${kind}" cx="${x.toFixed(2)}" cy="${y.toFixed(2)}" r="2.7"/>`;
  }).join("");
  return `<svg viewBox="0 0 400 280" role="img" aria-label="${esc(label)}">${context.map((g) => g.outline).join("")}${dots}${context.map((g) => g.label).join("")}</svg>`;
}
const namedVote = (vote) => ["agree", "disagree", "pass"].includes(vote) ? vote : "missing";
export function map(doc, selected = null) {
  const label = selected === null
    ? "People in the captured opinion map, all in grey. Neutral outlines and labels show captured opinion groups."
    : "People in the captured opinion map for the selected bloc: green consistently for, red consistently against, grey mixed or too few votes. Neutral outlines and labels show captured opinion groups.";
  return svg(doc.drawing, label, (p) => selected === null ? "ground" : (["consistent_for", "consistent_against", "mixed", "too_few"].includes(p.classes[selected]) ? p.classes[selected] : "ground"), doc.groups);
}
export function statementMap(doc, statement) {
  const column = doc.drawing_statements.indexOf(statement.id);
  if (column < 0) return '<p class="empty-map">Votes for this statement are not drawn in this capture.</p>';
  return svg(doc.drawing, `People voting on “${statement.text}”: green agree, red disagree, rings pass, dashes missing. Neutral outlines and labels show captured opinion groups.`, (p) => namedVote(p.votes[column]), doc.groups);
}
export const legend = '<p class="legend"><span class="agree">● Agree</span><span class="disagree">● Disagree</span><span>○ Pass</span><span>— Missing</span></p>';
function strip(rows, column) {
  if (!rows.length) return '<span class="small">No sampled people</span>';
  const marks = rows.map((p) => {
    const vote = p.votes[column];
    const kind = namedVote(vote);
    return `<span class="${kind}"></span>`;
  }).join("");
  return `<div class="strip" role="img" aria-label="Aligned votes from ${rows.length} sampled people">${marks}</div>`;
}
function counts(c) { return `${num(c.agree)} agree · ${num(c.disagree)} disagree · ${num(c.pass)} pass · ${num(c.missing)} missing`; }
export function setRows(doc, set, selected) {
  const ordered = people(doc, selected);
  const groups = [...doc.groups.map((g) => g.id), ...(doc.counts.ungrouped_people ? [null] : [])];
  const columns = groups.map((id) => ordered.filter((p) => p.group === id));
  const dense = columns.some((rows) => rows.length > 24) || groups.length > 3;
  const widths = columns.map((rows) => Math.max(120, rows.length * 8));
  const layout = dense ? ` style="--votes-width:${widths.reduce((a, b) => a + b, 0) + Math.max(0, groups.length - 1) * 12}px;--group-columns:${widths.map((w) => `${w}px`).join(" ")}"` : "";
  const headers = groups.map((g, i) => `<div><div class="group-heading"><strong>${esc(groupName(doc, g))}</strong><span>${num(set.groups.find((s) => s.group === g)?.people || 0)} people · ${columns[i].length} drawn</span></div></div>`).join("");
  const rows = set.core.map((id, i) => {
    const s = doc.statements.find((s) => s.id === id);
    if (!s) throw new Error("Missing visible core statement");
    const column = doc.drawing_statements.indexOf(id);
    return `<div class="statement-row"><div class="statement"><p>${esc(s.text)}</p><span class="small">${counts(s.counts)}</span><span class="small">For this bloc: ${set.orientations[i] === "agree" ? "agree" : "disagree"}</span></div><div class="vote-groups">${columns.map((rows) => `<div>${column < 0 ? '<span class="small">Votes not drawn</span>' : strip(rows, column)}</div>`).join("")}</div></div>`;
  }).join("");
  const note = "Each column is the same sampled person in every row. Green means agree, red disagree, a ring pass and a dash missing.";
  return `<p class="small" id="vote-strip-guide">${note}${dense ? " Scroll sideways through the groups to see every sampled person; statement text stays in place. Focus the vote area and use the arrow keys, or swipe." : ""}</p><div class="aligned${dense ? " dense" : ""}"${layout}${dense ? ' tabindex="0" role="region" aria-label="Aligned votes by opinion group" aria-describedby="vote-strip-guide"' : ""}><div class="vote-matrix"><div class="statement-row column-head"><div>Statement</div><div class="vote-groups">${headers}</div></div>${rows}</div></div>`;
}
function summary(set) {
  const eligible = set.counts.consistent_for + set.counts.consistent_against + set.counts.mixed;
  const same = set.counts.consistent_for + set.counts.consistent_against;
  return `<p><strong>${eligible ? pct(same / eligible) : "No eligible people"}</strong> ${eligible ? `take one side every time, among ${num(eligible)} people with at least three agree/disagree votes on this set.` : "with at least three agree/disagree votes."} ${set.expected.every_time_share === null ? "Expected share unavailable." : `${pct(set.expected.every_time_share)} expected from the two largest differences alone.`}</p><p class="small">${num(set.counts.consistent_for)} consistently for · ${num(set.counts.consistent_against)} consistently against · ${num(set.counts.mixed)} mixed · ${num(set.counts.too_few)} too few votes.</p>`;
}
export function selectedSet(doc, selected) {
  const set = doc.sets[selected];
  if (!set) return "";
  return `<h3>“${esc(set.heading)}”</h3>${summary(set)}${legend}${setRows(doc, set, selected)}<div class="where"><figure>${map(doc, selected)}<figcaption>Green: consistently for the aligned set. Red: consistently against. Grey: mixed or too few votes.</figcaption></figure><div><h3>Where this bloc sits</h3><p>These blocs can overlap. They do not replace the opinion groups.</p><p>“For” follows the choices named beside each statement; it can include disagreement.</p>${set.across_groups.supported ? '<p>The larger consistent side appears across all eligible groups.</p>' : ""}<p class="small">Held-out pair agreement: ${pct(set.held_out_pair_agreement)}; expected: ${pct(set.null_pair_agreement)}. This score uses people with at least two agree/disagree votes; it is separate from the every-time share.</p></div></div>`;
}
export function page(doc) {
  if (doc.schema !== "polis-blocs/1" || !Array.isArray(doc.sets) || !Array.isArray(doc.drawing) || doc.drawing.length > 1600) throw new Error("Invalid blocs document");
  const c = doc.counts;
  const versions = (doc.versions || []).filter((v) => /^[a-f0-9]{64}$/.test(v.numbers_sha256));
  const options = versions.map((v) => `<option value="${v.numbers_sha256}" ${v.numbers_sha256 === doc.version ? "selected" : ""}>${esc(date(v.read_at_ms))}</option>`).join("");
  const examples = doc.introductory_statements.map((id) => doc.statements.find((s) => s.id === id)).filter(Boolean);
  return `<main class="blocs"><header><p class="eyebrow">Polis · Blocs preview</p><h1>Sets of statements that reveal blocs.</h1><p class="lede">Some statements divide the opinion groups. Some sets of statements reveal differences within them.</p>${freshnessNotice({ readAt: doc.source.capture_ms, freshness: doc.freshness })}<p class="small">Topic source date: ${esc(doc.source_created_at ? date(doc.source_created_at) : "unavailable")}. Capture date: ${esc(date(doc.source.capture_ms))}. Activity counts do not establish whether the topic source is current.</p>${options ? `<label class="version">Saved capture <select id="capture-version">${options}</select></label>` : ""}</header>
  <section><h2>The conversation in this capture</h2><p>${num(c.conversation_people)} people in the conversation; ${num(c.captured_people)} captured; ${num(c.analysis_people)} eligible for analysis. ${num(c.grouped_people)} grouped and ${num(c.ungrouped_people)} ungrouped.</p><p>Each dot is a person. Neutral outlines enclose the drawn members of each captured opinion group; labels use the captured group names. Outlines can overlap. Ungrouped people have no outline.</p><div class="maps intro-maps"><figure>${map(doc)}<figcaption>${num(c.drawn_people)} of ${num(c.analysis_people)} eligible people drawn. This bounded sample is a snapshot projection; the captured opinion group labels are unchanged.</figcaption></figure>${examples.map((s) => `<figure class="statement-map">${statementMap(doc, s)}<figcaption><strong>“${esc(s.text)}”</strong><span class="small">${counts(s.counts)}</span></figcaption></figure>`).join("")}</div>${examples.length ? `<p class="small">Compare the same people in the same positions, coloured by their votes on each statement.</p>${legend}` : '<p class="small">No introductory comparison is available in this capture.</p>'}<details class="topic-map"><summary>Statements on the topic map</summary><figure>${svg(doc.statements,"Statements placed by topic; these are not people")}<figcaption>This map places statements, not people.</figcaption></figure></details></section>
  <section><h2>${doc.sets.length} ${doc.sets.length === 1 ? "set of statements" : "sets of statements"}</h2>${doc.withheld_sets ? `<p class="notice">${num(doc.withheld_sets)} sets withheld because a core statement is no longer visible. Counts describe the original capture.</p>` : ""}${doc.sets.length ? `<label>Choose a set <select id="bloc-choice">${doc.sets.map((s,i) => `<option value="${i}">${i+1}. ${esc(s.heading)}</option>`).join("")}</select></label><article id="selected-set" aria-live="polite">${selectedSet(doc,0)}</article>` : `<p class="notice">${doc.withheld_sets ? "No visible sets remain in this capture." : doc.evidence === "insufficient_evidence" ? "There is not enough evidence to identify a bloc in this capture." : "No set passed the evidence checks in this capture."}</p>`}</section>
  <section class="method"><h2>How this is measured</h2><p>Related statements are tested for consistent sides beyond the two largest vote differences. A set needs at least three statements and enough agree/disagree votes. Passes are observed, but never count as a side; missing votes remain missing.</p><p>Selection and fitting happen within training splits, then are checked on other people. All eight splits and thirty comparison worlds must be usable. Full-data fits are descriptive. These corrected checks can produce different results from the earlier experiment.</p><p>Pair-agreement validation uses at least two agree/disagree votes. The every-time display uses at least three. Counts cover all eligible people, while the drawing uses at most 1,600. Moderation removes entire affected sets; the remaining denominators still describe the capture.</p><p>No new opinion groups are made. Blocs can overlap, and do not identify people.</p></section></main>`;
}
