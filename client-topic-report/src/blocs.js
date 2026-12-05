import { esc, num } from "./words.js";
import { freshnessNotice } from "./freshness.js";
const pct = (value) => `${Math.round(value * 100)}%`;
const date = (value) => Number.isFinite(new Date(value).getTime()) ? new Date(value).toISOString().replace("T", " ").replace(/\.\d{3}Z$/, " UTC") : "unavailable";
const groupName = (doc, id) => id === null ? "Ungrouped" : `Group ${doc.groups.find((g) => g.id === id)?.label || id}`;
const rank = { consistent_for: 0, mixed: 1, consistent_against: 2, too_few: 3 };
export function people(doc, selected) {
  return [...doc.drawing].sort((a, b) => (a.group === null) - (b.group === null) || (a.group ?? 0) - (b.group ?? 0) || (rank[a.classes[selected]] ?? 3) - (rank[b.classes[selected]] ?? 3) || a.index - b.index);
}
function svg(points, kind, label, selected = -1) {
  const drawable = points.filter((p) => p.position?.every(Number.isFinite));
  if (!drawable.length) return '<p class="empty-map">No drawable map in this capture.</p>';
  const xs = drawable.map((p) => p.position[0]), ys = drawable.map((p) => p.position[1]);
  const minX = Math.min(...xs), minY = Math.min(...ys), dx = Math.max(...xs) - minX || 1, dy = Math.max(...ys) - minY || 1;
  const dots = drawable.map((p) => {
    const vote = kind === "people" ? (p.classes[selected] || "ground") : "ground";
    return `<circle class="${vote}" cx="${(18 + (p.position[0] - minX) / dx * 364).toFixed(2)}" cy="${(18 + (p.position[1] - minY) / dy * 244).toFixed(2)}" r="2.7"/>`;
  }).join("");
  return `<svg viewBox="0 0 400 280" role="img" aria-label="${esc(label)}">${dots}</svg>`;
}
export function map(doc, selected = -1) {
  return svg(doc.drawing, "people", "People in the captured opinion map; colours show the selected bloc", selected);
}
export const legend = '<p class="legend"><span class="agree">● Agree</span><span class="disagree">● Disagree</span><span>○ Pass</span><span>— Missing</span></p>';
function strip(rows, column) {
  if (!rows.length) return '<span class="small">No sampled people</span>';
  const marks = rows.map((p) => {
    const vote = p.votes[column];
    const kind = ["agree", "disagree", "pass"].includes(vote) ? vote : "missing";
    return `<span class="${kind}"></span>`;
  }).join("");
  return `<div class="strip" role="img" aria-label="Aligned votes from ${rows.length} sampled people">${marks}</div>`;
}
function counts(c) { return `${num(c.agree)} agree · ${num(c.disagree)} disagree · ${num(c.pass)} pass · ${num(c.missing)} missing`; }
export function setRows(doc, set, selected) {
  const ordered = people(doc, selected);
  const groups = [...doc.groups.map((g) => g.id), ...(doc.counts.ungrouped_people ? [null] : [])];
  const columns = groups.map((id) => ordered.filter((p) => p.group === id));
  const headers = groups.map((g, i) => `<div><strong>${esc(groupName(doc, g))}</strong><span>${num(set.groups.find((s) => s.group === g)?.people || 0)} people · ${columns[i].length} drawn</span></div>`).join("");
  const rows = set.core.map((id, i) => {
    const s = doc.statements.find((s) => s.id === id);
    if (!s) throw new Error("Missing visible core statement");
    const column = doc.drawing_statements.indexOf(id);
    return `<div class="statement-row"><div class="statement"><p>${esc(s.text)}</p><span class="small">${counts(s.counts)}</span><span class="small">For this bloc: ${set.orientations[i] === "agree" ? "agree" : "disagree"}</span></div><div class="vote-groups">${columns.map((rows) => `<div>${column < 0 ? '<span class="small">Votes not drawn</span>' : strip(rows, column)}</div>`).join("")}</div></div>`;
  }).join("");
  return `<div class="aligned"><div class="statement-row column-head"><div>Each column is the same sampled person in every row.</div><div class="vote-groups">${headers}</div></div>${rows}</div>`;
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
  <section><h2>The conversation in this capture</h2><p>${num(c.conversation_people)} people in the conversation; ${num(c.captured_people)} captured; ${num(c.analysis_people)} eligible for analysis. ${num(c.grouped_people)} grouped and ${num(c.ungrouped_people)} ungrouped.</p><div class="maps"><figure>${map(doc)}<figcaption>${num(c.drawn_people)} of ${num(c.analysis_people)} eligible people drawn. This bounded sample is a snapshot projection; the captured opinion group labels are unchanged.</figcaption></figure><figure>${svg(doc.statements,"statements","Statements placed by topic; these are not people")}<figcaption>Statements on the topic map. This map places statements, not people.</figcaption></figure></div>${examples.length ? `<h3>Two statements to compare</h3>${examples.map((s) => `<p>“${esc(s.text)}” <span class="small">${counts(s.counts)}</span></p>`).join("")}` : '<p class="small">No introductory comparison is available in this capture.</p>'}</section>
  <section><h2>${doc.sets.length} ${doc.sets.length === 1 ? "set of statements" : "sets of statements"}</h2>${doc.withheld_sets ? `<p class="notice">${num(doc.withheld_sets)} sets withheld because a core statement is no longer visible. Counts describe the original capture.</p>` : ""}${doc.sets.length ? `<label>Choose a set <select id="bloc-choice">${doc.sets.map((s,i) => `<option value="${i}">${i+1}. ${esc(s.heading)}</option>`).join("")}</select></label><article id="selected-set" aria-live="polite">${selectedSet(doc,0)}</article>` : `<p class="notice">${doc.withheld_sets ? "No visible sets remain in this capture." : doc.evidence === "insufficient_evidence" ? "There is not enough evidence to identify a bloc in this capture." : "No set passed the evidence checks in this capture."}</p>`}</section>
  <section class="method"><h2>How this is measured</h2><p>Related statements are tested for consistent sides beyond the two largest vote differences. A set needs at least three statements and enough agree/disagree votes. Passes are observed, but never count as a side; missing votes remain missing.</p><p>Selection and fitting happen within training splits, then are checked on other people. All eight splits and thirty comparison worlds must be usable. Full-data fits are descriptive. These corrected checks can produce different results from the earlier experiment.</p><p>Pair-agreement validation uses at least two agree/disagree votes. The every-time display uses at least three. Counts cover all eligible people, while the drawing uses at most 1,600. Moderation removes entire affected sets; the remaining denominators still describe the capture.</p><p>No new opinion groups are made. Blocs can overlap, and do not identify people.</p></section></main>`;
}
