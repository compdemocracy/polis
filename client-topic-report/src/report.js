/*
 * The stored document (polis-topic-report/1) as the page reads it. Every number
 * here is the document's own, except what only orders or draws: a comment's
 * importance steadied where votes are few, the interval behind a tick, and
 * where a comment stands as one word.
 *
 * Votes are named counts everywhere: [agree, disagree, pass, voted].
 */
import { readFreshness } from "./freshness.js";
import { estimates } from "./tokens.js";
import { days, modelName, smart } from "./words.js";

/* A comment needs this many voters before its importance can place it. */
const FLOOR = 20;
/* A comment shown as an example of a topic needs this many. */
const EXAMPLE = 25;

const counts = (v) => [v.agree, v.disagree, v.pass, v.agree + v.disagree + v.pass];
const KIND = { agree: "yes", disagree: "no", not_enough: "not", too_few_votes: "few" };

/* Where the groups stand on a comment together, from each one's side. */
function stand(sides) {
  const agrees = sides.map((s) => s === "agrees");
  const disagrees = sides.map((s) => s === "disagrees" || s === "nobody_agreed");
  if (!sides.length) return "mixed";
  if (agrees.every(Boolean)) return "agree";
  if (disagrees.every(Boolean)) return "disagree";
  if (agrees.some(Boolean) && disagrees.some(Boolean)) return "opposed";
  return sides.includes("too_few_votes") ? "few" : "mixed";
}

function comment(c) {
  const g = c.groups.map(counts);
  return {
    id: c.id,
    text: smart(c.text.replace(/\s+/g, " ").trim()),
    all: counts(c.votes),
    g,
    share: g.map((v) => (v[0] + 1) / (v[0] + v[1] + 2)),
    voters: counts(c.votes)[3],
    important: c.important,
    importance: c.importance,
    consensus: c.consensus,
    either: c.consensus_either_way,
    distance: c.distance,
    kind: KIND[c.inclusion],
    sameSide: c.same_side,
    stand: stand(c.sides),
    steady: null,
  };
}

/* A comment's importance for ordering only: the share of its voters who said
   important, pulled toward the conversation's own share by k voters' worth, k by
   the method of moments. Without it a comment with one voter would come first. */
function steady(comments) {
  const on = comments.filter((c) => c.importance !== null && c.voters >= FLOOR);
  if (on.length < 2) {
    on.forEach((c) => (c.steady = c.importance));
    return;
  }
  const sum = (f) => on.reduce((a, c) => a + f(c), 0);
  const p0 = sum((c) => c.important) / sum((c) => c.voters);
  const mean = sum((c) => c.importance) / on.length;
  const between = sum((c) => (c.importance - mean) ** 2) / (on.length - 1) - sum((c) => (p0 * (1 - p0)) / c.voters) / on.length;
  const k = between > 1e-9 ? Math.max(0, (p0 * (1 - p0)) / between - 1) : 1e6;
  on.forEach((c) => (c.steady = (c.important + k * p0) / (c.voters + k)));
}

/* The few comments of a topic written out beside its chart: the most important,
   the most agreed and the most divided. A small topic has all of its comments. */
function examples(topic) {
  const mid = (c) => (c.consensus === null ? 0.5 : c.consensus);
  if (!topic.chart) return topic.comments.slice().sort((a, b) => mid(b) - mid(a) || b.voters - a.voters);
  const big = topic.comments.length >= 100;
  const out = [];
  const add = (from, n) => {
    for (const c of from) {
      if (n <= 0) break;
      if (!out.includes(c)) {
        out.push(c);
        n -= 1;
      }
    }
  };
  const from = (keep, order) => topic.comments.filter(keep).sort(order);
  add(from((c) => c.steady !== null, (a, b) => b.steady - a.steady), big ? 3 : 2);
  add(from((c) => c.stand === "agree" && c.voters >= EXAMPLE, (a, b) => b.consensus - a.consensus), big ? 2 : 1);
  add(from((c) => c.stand === "opposed" && c.voters >= EXAMPLE, (a, b) => b.distance - a.distance), big ? 3 : 2);
  if (!out.length) add(from(() => true, (a, b) => b.voters - a.voters), 3);
  return out.sort((a, b) => mid(a) - mid(b));
}

/* A run can store a topic's name with its number in front ("0_3: Clean water"). */
const topicName = (t) => smart(t.name.startsWith(t.id + ": ") ? t.name.slice(t.id.length + 2) : t.name);

export const citations = (sentences) => [...new Set(sentences.flatMap((s) => s.clauses.flatMap((c) => c.citations)))];

/* The votes axis of the charts, one for the whole conversation. */
const NICE = [1, 3, 10, 30, 100, 300, 1000, 3000, 10000, 30000, 100000, 300000, 1000000];
export function votesAxis(voters) {
  const most = Math.max(1, ...voters);
  const least = Math.max(most > 30 ? 10 : 1, Math.min(...voters));
  const first = NICE.filter((v) => v <= least).pop();
  const last = NICE.find((v) => v >= most && v > first) || most;
  return { lo: 0.8 * first, hi: last, ticks: NICE.filter((v) => v >= first && v <= last) };
}

export function readDocument(doc) {
  const comments = doc.comments.map(comment);
  const byId = new Map(comments.map((c) => [c.id, c]));
  steady(comments);
  const groups = doc.groups.map((g) => ({ label: g.label, members: g.members, representative: g.representative.map((r) => r.comment) }));
  const several = groups.length > 1;

  // A comment can be taken out of a report after it was stored. A topic with none left is not shown.
  const shown = doc.topics.filter((t) => t.comments.length);
  // The tokens of each text a topic shown can have generated, and of them all (tokens.js).
  const generate = estimates(doc, shown);
  const topics = shown.map((t, i) => {
    const own = t.comments.map((id) => byId.get(id));
    const topic = {
      id: t.id,
      level: t.level,
      name: topicName(t),
      also: t.also.map(topicName),
      place: i + 1,
      comments: own,
      votes: own.reduce((a, c) => a + c.voters, 0),
      importance: t.importance,
      consensus: t.consensus,
      included: t.included.map((id) => byId.get(id)),
      divided: own.filter((c) => c.stand === "opposed").length,
      // Where a group's share of agree is not known there is no place for a dot.
      chart: own.length >= 8 && groups.length > 0,
      narrative: t.narrative,
      statement: t.statement,
      cites: t.statement ? citations(t.statement.sentences) : [],
      gen: generate.byTopic.get(t.id),
      inside: null,
      holds: [],
    };
    topic.examples = examples(topic);
    return topic;
  });
  const topicById = new Map(topics.map((t) => [t.id, t]));
  shown.forEach((t) => {
    const up = t.inside && topicById.get(t.inside);
    if (up) {
      topicById.get(t.id).inside = up;
      up.holds.push(topicById.get(t.id));
    }
  });

  const texts = topics.flatMap((t) => [t.narrative, t.statement]).concat(doc.how_groups_differ).filter(Boolean);
  return {
    title: smart(doc.conversation.title),
    people: doc.conversation.participants,
    dates: days(doc.conversation.first_vote_ms, doc.conversation.last_vote_ms),
    submitted: doc.conversation.comments,
    heldBack: doc.held_back,
    topicsMade: doc.topics.length,
    readAt: doc.read_at_ms,
    freshness: readFreshness(doc.freshness, doc.read_at_ms),
    run: doc.run,
    math: doc.math,
    rule: doc.rule,
    groups,
    grouped: groups.reduce((a, g) => a + g.members, 0),
    difference: doc.how_groups_differ,
    byImportance: doc.order === "importance",
    votes: comments.reduce((a, c) => a + c.voters, 0),
    importance: doc.totals.importance,
    consensus: doc.totals.consensus,
    comments,
    byId,
    topics,
    topicById,
    statements: topics.filter((t) => t.statement),
    narratives: topics.filter((t) => t.narrative),
    generate: generate.all,
    models: [...new Set(texts.map((t) => t.made.model))],
    axis: votesAxis(comments.length ? comments.map((c) => c.voters) : [1]),
    // "All groups", never a number of them, whatever the number. One group is not all groups.
    say: several
      ? { all: "all groups", agree: "all groups agree", disagree: "all groups disagree", split: "groups are split" }
      : { all: "the group", agree: "the group agrees", disagree: "the group disagrees", split: "the group is split" },
  };
}

/* Where a comment stands against the inclusion threshold, in words. Where the
   groups do not all lean the same way the page does not say that they do. */
export function status(report, c) {
  if (!report.groups.length) return ""; // consensus is the groups'
  const enough = "enough consensus to include";
  const together = c.sameSide || report.groups.length === 1;
  if (c.kind === "yes") return together ? `${enough}: ${report.say.agree}` : enough;
  if (c.kind === "no") return together ? `${enough}: ${report.say.disagree}` : `${enough}, on disagreeing`;
  if (c.kind === "few") return report.groups.length > 2 ? "too few votes from some group to include" : report.groups.length === 2 ? "too few votes from one group to include" : "too few votes to include";
  return "not enough consensus to include";
}

/* What of a topic had enough consensus, in one sentence without its full stop. */
export function finding(report, t) {
  const n = t.comments.length;
  if (!report.groups.length) return n === 1 ? "The one comment on this topic" : `The ${n} comments on this topic`;
  const had = t.included.length;
  const rejected = t.included.filter((c) => c.kind === "no");
  // Consensus is among all groups; with one group the page says it as before.
  const enough = report.groups.length >= 2 ? "enough consensus amongst all groups to include" : "high enough consensus to include";
  if (n === 1) return `The one comment on this topic ${had ? "had" : "did not have"} ${enough}` + (rejected.length ? `, because ${report.say.disagree}` : "");
  let s = (had === 0 ? `None of the ${n}` : had === n ? `All ${n}` : `${had} of ${n}`) + ` comments on this topic had ${enough}`;
  if (rejected.length) s += rejected.every((c) => c.sameSide || report.groups.length === 1) ? `, ${rejected.length} of them because ${report.say.disagree}` : `, ${rejected.length} of them on disagreeing`;
  // What the model was given is not known any more once a comment was taken out.
  if (t.statement && !report.heldBack && had > t.statement.offered.length) {
    const offered = t.statement.offered.length;
    s += `. The ${offered} ${report.byImportance ? "most important" : "with the most consensus"} ${t.cites.length === offered ? "are in" : "could go in"} the statement`;
  }
  return s;
}

/* The comments that had enough consensus and are not in the topic's statement. */
export const notUsed = (t) => t.included.filter((c) => !t.cites.includes(c.id));

/* What made the report, in one line: the models of its texts, if it has any. */
export function method(report) {
  const models = [...new Set(report.models.map(modelName))];
  return models.length ? `${models.join(", ")}, raw vote counts, aggregate statistics` : "Raw vote counts, aggregate statistics";
}
