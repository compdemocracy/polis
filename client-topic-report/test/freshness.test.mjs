import { test } from "node:test";
import assert from "node:assert/strict";
import { freshnessNotice, readFreshness } from "../src/freshness.js";
import { readDocument } from "../src/report.js";
import { overviewPage } from "../src/overview.js";
import { statementPage } from "../src/statement.js";
import { howPage } from "../src/how.js";
import { fixture, links, textOf } from "./fixtures.mjs";

const words = (html) => textOf(html).replace(/ +\./g, ".").trim();
const doc = fixture("three-groups.report");
const at = doc.read_at_ms;
const stamp = new Date(at).toISOString().replace("T", " ").replace(/\.\d{3}Z$/, " UTC");
const fresh = (status, votes, comments) => ({ status, captured_at_ms: at, new_votes: votes, new_comments: comments });

for (const [value, expected] of [
  [fresh("stale", 1234, 2), "Stale: 1,234 new votes and 2 new comments"],
  [fresh("stale", 1, 0), "Stale: 1 new vote and 0 new comments"],
  [fresh("stale", 0, 1), "Stale: 0 new votes and 1 new comment"],
  [fresh("fresh", 0, 0), "Fresh: 0 new votes and 0 new comments"],
]) {
  test(`every page plainly shows ${expected}`, () => {
    const report = readDocument({ ...doc, freshness: value });
    assert.deepEqual(report.freshness, value);
    for (const html of [overviewPage(report, links), statementPage(report, links, report.statements[0]), howPage(report, links)]) {
      assert.ok(words(html).includes(`${expected} since ${stamp}.`));
      assert.equal(html.split('class="freshness"').length, 2);
    }
  });
}

test("missing, malformed or contradictory freshness never becomes fresh", () => {
  for (const value of [undefined, null, {}, { status: "unknown", captured_at_ms: at },
    fresh("stale", -1, 2), fresh("stale", "2", 0), fresh("stale", 1.5, 0),
    fresh("stale", Number.MAX_SAFE_INTEGER + 1, 0), fresh("stale", Infinity, 0),
    fresh("fresh", 1, 0), fresh("stale", 0, 0), fresh("unexpected", 0, 0),
    { ...fresh("stale", 1, 0), captured_at_ms: at + 1 }]) {
    const report = readDocument({ ...doc, freshness: value });
    assert.equal(report.freshness.status, "unknown");
    const text = words(freshnessNotice(report));
    assert.ok(text.includes(`Freshness unknown. Snapshot from ${stamp}.`));
    assert.doesNotMatch(text, /0 new|Stale:|Fresh:/);
  }
  assert.equal(readFreshness(fresh("fresh", 0, 0), NaN).status, "unknown");
});

test("the notice uses the numbers capture time even when text finishes later", () => {
  const report = readDocument({ ...doc, freshness: fresh("stale", 9, 3) });
  report.statements[0].statement.made.finished_at_ms = at + 86400000;
  assert.ok(words(freshnessNotice(report)).endsWith(`since ${stamp}.`));
  assert.match(freshnessNotice({ readAt: '<script>', freshness: null }), /an unknown time/);
  assert.doesNotMatch(freshnessNotice({ readAt: '<script>', freshness: null }), /<script>/);
});
