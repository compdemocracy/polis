// The estimates of tokens beside each button that generates a text (src/tokens.js),
// held to the request queue-rs/polis-topic-map/src/report_text.rs builds.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { BYTES_PER_TOKEN, INSTRUCTIONS_BYTES, INSTRUCTIONS_SHA256, MAX_TOKENS, NARRATIVE_VOTERS, estimates, evidence, statementPossible, tokensIn, tokensOut } from "../src/tokens.js";
import { readDocument } from "../src/report.js";
import { fixture } from "./fixtures.mjs";

const RUST = join(dirname(fileURLToPath(import.meta.url)), "../../queue-rs/polis-topic-map/src/report_text.rs");
const rust = readFileSync(RUST, "utf8");
const CHANGED = "report_text.rs changed: bring src/tokens.js and this test up to date with it";

test("the instructions report_text.rs sends are the ones whose length and SHA-256 tokens.js counts", () => {
  const m = /pub const INSTRUCTIONS: &str = "([^"\\]*)";/.exec(rust);
  assert.ok(m, `${CHANGED}: its INSTRUCTIONS are not one plain string literal any more`);
  const text = m[1];
  assert.equal(createHash("sha256").update(text, "utf8").digest("hex"), INSTRUCTIONS_SHA256, CHANGED);
  assert.equal(Buffer.byteLength(text, "utf8"), INSTRUCTIONS_BYTES, CHANGED);
});

test("the request's max_tokens, the comments it gives and the shape of its message are the ones tokens.js mirrors", () => {
  for (const line of [
    "pub const MAX_TOKENS: u64 = 32_000;",
    "Self::Narrative(_) => MAX_TOKENS,",
    "_ => 16_000,",
    `.any(|c| c.id == *id && c.votes.voters() >= ${NARRATIVE_VOTERS})`,
    "topic.offered(&report.rule).to_vec(),",
    'let sentence = json!({"clauses":[{"text":"<words>","citations":[0]}]});',
    'json!({"lead":sentence,"paragraphs":[{"title":"<title>","sentences":[sentence]}]}),',
    'json!({"sentences":[sentence]}),',
    'json!({"id":topic.id,"name":topic.name}),',
    'let evidence = json!({"task":task,"detail":detail,"groups":report.groups.iter().map(|g| &g.label).collect::<Vec<_>>(),"comments":comments,"reply_shape":shape});',
    '"system":INSTRUCTIONS,"messages":[{"role":"user","content":evidence.to_string()}]',
    'tag = "kind",\n    content = "topic",\n    rename_all = "snake_case",',
  ])
    assert.ok(rust.includes(line), `${CHANGED}: ${line}`);
  assert.deepEqual(MAX_TOKENS, { narrative: 32000, statement: 16000 });
});

test("tokens in: the instructions and the message, at 2.5 bytes a token, rounded up", () => {
  const doc = fixture("three-groups.report");
  const t = doc.topics.find((x) => x.id === "0_1");
  const byId = new Map(doc.comments.map((c) => [c.id, c]));
  const voters = (c) => c.votes.agree + c.votes.disagree + c.votes.pass;
  const sentence = '{"clauses":[{"text":"<words>","citations":[0]}]}';
  const message = (kind, ids, shape) =>
    `{"comments":[${ids.map((id) => JSON.stringify(byId.get(id))).join(",")}],"detail":{"id":"0_1","name":${JSON.stringify(t.name)}},"groups":${JSON.stringify(doc.groups.map((g) => g.label))},"reply_shape":${shape},"task":{"kind":"${kind}","topic":"0_1"}}`;
  const narrative = message("narrative", t.comments.filter((id) => voters(byId.get(id)) >= 25), `{"lead":${sentence},"paragraphs":[{"title":"<title>","sentences":[${sentence}]}]}`);
  const statement = message("statement", t.included.slice(0, doc.rule.statement_most), `{"sentences":[${sentence}]}`);
  assert.equal(evidence(doc, t, "narrative"), narrative);
  assert.equal(evidence(doc, t, "statement"), statement);
  assert.equal(BYTES_PER_TOKEN, 2.5);
  assert.equal(tokensIn(doc, t, "narrative"), Math.ceil((1385 + Buffer.byteLength(narrative)) / 2.5));
  assert.equal(tokensIn(doc, t, "statement"), Math.ceil((1385 + Buffer.byteLength(statement)) / 2.5));
  // A comment's words in another script count by their bytes.
  const wide = structuredClone(doc);
  wide.comments.find((c) => c.id === t.included[0]).text = "é".repeat(100);
  const message2 = evidence(wide, t, "statement");
  assert.equal(Buffer.byteLength(message2) - message2.length, 100, "two bytes for each é");
  assert.equal(tokensIn(wide, t, "statement"), Math.ceil((1385 + Buffer.byteLength(message2)) / 2.5));
});

test("tokens out: the mean of what the texts of the same kind in the report wrote, else the most a call can write", () => {
  const doc = fixture("three-groups.report");
  const n = doc.topics.filter((t) => t.narrative).map((t) => t.narrative.made.output_tokens);
  assert.ok(n.length > 0);
  assert.equal(tokensOut(doc, "narrative"), Math.round(n.reduce((a, b) => a + b, 0) / n.length));
  const two = structuredClone(doc);
  const t = two.topics.find((x) => x.narrative);
  two.topics.push({ ...structuredClone(t), id: "9_9", narrative: { ...structuredClone(t.narrative), made: { ...t.narrative.made, output_tokens: 1001 } } });
  assert.equal(tokensOut(two, "narrative"), Math.round((n.reduce((a, b) => a + b, 0) + 1001) / (n.length + 1)));
  const none = fixture("biodiversity.report");
  assert.ok(none.topics.every((t) => !t.narrative && !t.statement));
  assert.equal(tokensOut(none, "narrative"), 32000);
  assert.equal(tokensOut(none, "statement"), 16000);
});

test("which topics get a button: a narrative report wherever there is none; a statement where there is none and enough comments had enough consensus", () => {
  for (const name of ["three-groups.report", "three-groups.reader", "biodiversity.report"]) {
    const doc = fixture(name);
    const { byTopic, all } = estimates(doc);
    let narratives = 0;
    let statements = 0;
    for (const t of doc.topics) {
      const e = byTopic.get(t.id);
      assert.equal(!!e.narrative, !t.narrative, `${name} ${t.id}`);
      assert.equal(!!e.statement, !t.statement && t.included.length >= doc.rule.statement_least, `${name} ${t.id}`);
      assert.equal(!!e.statement, statementPossible(doc, t));
      if (e.narrative) narratives++;
      if (e.statement) statements++;
    }
    const sum = (kind, f) => doc.topics.reduce((a, t) => a + (byTopic.get(t.id)[kind] ? f(byTopic.get(t.id)[kind]) : 0), 0);
    for (const [kind, count] of [["narrative", narratives], ["statement", statements]]) {
      if (!count) assert.equal(all[kind], null, `${name} ${kind}`);
      else assert.deepEqual(all[kind], { in: sum(kind, (e) => e.in), out: sum(kind, (e) => e.out), topics: count }, `${name} ${kind}`);
    }
  }
  // The rule's own least number, from the document.
  const doc = fixture("biodiversity.report");
  const t = doc.topics.find((x) => x.included.length === doc.rule.statement_least - 1) || doc.topics.find((x) => x.included.length > 0);
  const raised = structuredClone(doc);
  raised.rule.statement_least = t.included.length;
  assert.equal(statementPossible(raised, raised.topics.find((x) => x.id === t.id)), true);
  raised.rule.statement_least = t.included.length + 1;
  assert.equal(statementPossible(raised, raised.topics.find((x) => x.id === t.id)), false);
});

test("the page reads the estimates for the topics it shows", () => {
  const doc = fixture("three-groups.report");
  const report = readDocument(doc);
  const { byTopic, all } = estimates(doc, doc.topics.filter((t) => t.comments.length));
  for (const t of report.topics) assert.deepEqual(t.gen, byTopic.get(t.id));
  assert.deepEqual(report.generate, all);
});
