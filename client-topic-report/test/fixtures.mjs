// The report document's own fixtures, made by its contract (queue-rs/polis-contracts).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { howPage } from "../src/how.js";
import { addresses } from "../src/load.js";
import { everyComment, overviewPage, topicBody } from "../src/overview.js";
import { pictureButton } from "../src/marks.js";
import { statementPage } from "../src/statement.js";
import { unclusteredPage } from "../src/unclustered.js";
import { statementsPage } from "../src/statements.js";

const dir = join(dirname(fileURLToPath(import.meta.url)), "../../queue-rs/polis-contracts/tests/fixtures/topic-report");
export const fixture = (name) => JSON.parse(readFileSync(join(dir, name + ".json"), "utf8"));
export const links = { ...addresses("2fixture"), host: "polis.example" };

/* Everything the page can show of a report, whatever is opened. */
export const allPages = (report) =>
  [
    overviewPage(report, links),
    unclusteredPage(report, links),
    ...report.topics.map((t) => topicBody(report, links, t)),
    ...report.topics.map((t) => everyComment(report, t, "agreed", (c) => pictureButton(report, c))),
    ...report.statements.map((t) => statementPage(report, links, t)),
    ...(report.statements.length ? [statementsPage(report, links)] : []),
    howPage(report, links),
  ].join("\n");

/* The same report with every word people or a model wrote replaced, so that what is left is the page's own. */
export function ownWords(doc) {
  const d = structuredClone(doc);
  d.comments.forEach((c) => (c.text = "Words."));
  d.topics.forEach((t) => (t.name = "Topic"));
  const texts = [d.how_groups_differ, ...d.topics.flatMap((t) => [t.narrative, t.statement])].filter(Boolean);
  const blank = (x) => {
    if (!x || typeof x !== "object") return;
    if (Array.isArray(x.clauses)) x.clauses.forEach((c) => (c.text = "words"));
    Object.values(x).forEach(blank);
  };
  texts.forEach(blank);
  return d;
}

/* The same report with n topics: its own in order, then again, each copy under
   an id of its own and inside the copy of its own parent. */
export function repeated(doc, n) {
  const d = structuredClone(doc);
  const len = doc.topics.length;
  const idIn = (id, round) => (round ? `${id.split("_")[0]}_${1000 * round + Number(id.split("_")[1])}` : id);
  d.topics = Array.from({ length: n }, (_, i) => {
    const round = Math.floor(i / len);
    const t = structuredClone(doc.topics[i % len]);
    t.id = idIn(t.id, round);
    if (t.inside) t.inside = idIn(t.inside, round);
    return t;
  });
  return d;
}

/* Fails with the few words around what should not be there. */
export function absent(text, pattern, message = "") {
  const m = pattern.exec(text);
  assert.ok(!m, m && `${message} ${m[0]}: …${text.slice(Math.max(0, m.index - 80), m.index + 80)}…`);
}

/* The words a reader reads, without the markup. */
export const textOf = (html) =>
  html
    .replace(/<svg[\s\S]*?<\/svg>/g, " ")
    .replace(/<[^>]*>/g, " ")
    .replace(/&nbsp;/g, " ")
    .replace(/\s+/g, " ");

/* The public two-group conversation as if the math had made fewer groups. */
export function withGroups(doc, keep) {
  const d = structuredClone(doc);
  d.groups = d.groups.slice(0, keep);
  d.apart = [];
  for (const c of d.comments) {
    c.groups = c.groups.slice(0, keep);
    c.sides = c.sides.slice(0, keep);
    c.same_side = false;
    const v = c.groups[0];
    c.consensus = v ? (v.agree + 1) / (v.agree + v.disagree + 2) : null;
    c.consensus_either_way = v ? Math.max(c.consensus, 1 - c.consensus) : null;
    c.distance = v ? 0 : null;
    c.inclusion = !v ? "too_few_votes" : c.consensus >= 0.8 ? "agree" : c.consensus <= 0.2 ? "disagree" : "not_enough";
  }
  const byId = new Map(d.comments.map((c) => [c.id, c]));
  for (const t of d.topics) {
    t.included = t.comments.filter((id) => ["agree", "disagree"].includes(byId.get(id).inclusion));
    const mean = (f) => (keep ? t.comments.reduce((a, id) => a + f(byId.get(id)), 0) / t.comments.length : null);
    t.consensus = mean((c) => c.consensus);
    t.consensus_either_way = mean((c) => c.consensus_either_way);
  }
  return d;
}
