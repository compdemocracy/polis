/* The tokens a narrative report or a collective statement of one topic would
   take, before it is generated: the numbers its button shows, and their totals.

   Tokens in are counted from the request queue-rs/polis-topic-map/src/report_text.rs
   builds for the topic (request()): its instructions, sent as the system prompt,
   and the evidence sent as the one message. The evidence is the task, the
   topic's id and name, the groups' labels, the comments given and the shape of
   the reply. A narrative report is given the topic's comments with at least 25
   voters; a collective statement the first rule.statement_most of the topic's
   comments with enough consensus to include (Topic::offered). There is no
   tokenizer here, so a token is taken as 2.5 bytes of UTF-8, rounded up:
   measured on the six texts of one stored report that this prompt wrote, from
   2.38 to 2.64 bytes per token, 2.49 over all six. The comments are the
   document's own objects, as the request serializes them; a number Rust writes
   as "1.0" is one byte longer there.

   Tokens out are estimated: the mean of the output tokens (thinking included)
   of the texts of the same kind already in this report, rounded; where there
   is none, the request's max_tokens, the most one call can write.

   The instructions are not copied here: their length and SHA-256 are, and
   test/tokens.test.mjs fails when report_text.rs's instructions, max_tokens or
   the shape of its request change. */

export const INSTRUCTIONS_BYTES = 1385;
export const INSTRUCTIONS_SHA256 = "158027984b82be6a149f9fbbddcf21fe9e900fef308d871b2c32de92d6b1668a";
export const BYTES_PER_TOKEN = 2.5;
/* Task::max_tokens: MAX_TOKENS for a narrative report, 16_000 for a statement. */
export const MAX_TOKENS = { narrative: 32000, statement: 16000 };
/* A narrative report is written from the topic's comments with this many voters or more. */
export const NARRATIVE_VOTERS = 25;

const SENTENCE = { clauses: [{ text: "<words>", citations: [0] }] };
const REPLY = {
  narrative: { lead: SENTENCE, paragraphs: [{ title: "<title>", sentences: [SENTENCE] }] },
  statement: { sentences: [SENTENCE] },
};

const voters = (c) => c.votes.agree + c.votes.disagree + c.votes.pass;
export const bytes = (s) => new TextEncoder().encode(s).length;
export const tokens = (n) => Math.ceil(n / BYTES_PER_TOKEN);

/* A collective statement is possible for a topic that has none, when the rule's
   least number of its comments had enough consensus to include
   (rule.statement_least, 3 in the product). report_text.rs also asks that the
   rule chose the topic for a narrative report; that half is left out here,
   since a narrative report can be generated for every topic. */
export const statementPossible = (doc, t) => !t.statement && t.included.length >= doc.rule.statement_least;

/* The comments a text of this kind is written from, as report_text.rs gives them. */
export function given(doc, t, kind) {
  const byId = new Map(doc.comments.map((c) => [c.id, c]));
  const ids = kind === "narrative" ? t.comments.filter((id) => byId.has(id) && voters(byId.get(id)) >= NARRATIVE_VOTERS) : t.included.slice(0, doc.rule.statement_most);
  return ids.map((id) => byId.get(id)).filter(Boolean);
}

/* The one message of the request, as report_text.rs writes it (its keys in serde_json's order). */
export const evidence = (doc, t, kind) =>
  JSON.stringify({
    comments: given(doc, t, kind),
    detail: { id: t.id, name: t.name },
    groups: doc.groups.map((g) => g.label),
    reply_shape: REPLY[kind],
    task: { kind, topic: t.id },
  });

export const tokensIn = (doc, t, kind) => tokens(INSTRUCTIONS_BYTES + bytes(evidence(doc, t, kind)));

/* The mean of what the texts of this kind in the report wrote, or the most one call can write. */
export function tokensOut(doc, kind) {
  const made = doc.topics.map((t) => t[kind]).filter(Boolean).map((x) => x.made.output_tokens);
  return made.length ? Math.round(made.reduce((a, n) => a + n, 0) / made.length) : MAX_TOKENS[kind];
}

/* For each topic (of `topics`, the document's own by default) the estimate of each
   text it can have generated, or null; and over them all, the totals, or null
   where no topic would get one. */
export function estimates(doc, topics = doc.topics) {
  const out = { narrative: tokensOut(doc, "narrative"), statement: tokensOut(doc, "statement") };
  const can = { narrative: (t) => !t.narrative, statement: (t) => statementPossible(doc, t) };
  const byTopic = new Map();
  const all = {};
  for (const kind of ["narrative", "statement"]) {
    let sum = null;
    for (const t of topics) {
      const e = can[kind](t) ? { in: tokensIn(doc, t, kind), out: out[kind] } : null;
      if (!byTopic.has(t.id)) byTopic.set(t.id, {});
      byTopic.get(t.id)[kind] = e;
      if (e) sum = { in: (sum ? sum.in : 0) + e.in, out: (sum ? sum.out : 0) + e.out, topics: (sum ? sum.topics : 0) + 1 };
    }
    all[kind] = sum;
  }
  return { byTopic, all };
}
