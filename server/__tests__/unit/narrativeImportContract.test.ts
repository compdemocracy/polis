// External agent narrative import v1: the bodies Node's validator accepts and
// refuses are the ones the Rust contract (queue-rs/polis-contracts,
// delphi_narrative_exchange.rs) accepts and refuses. Both read
// __tests__/fixtures/narrative-import/cases.json; the Rust tests also compare
// the schema the inputs answer serves with schema.json, which this test
// compares with the TypeScript schema.

import { describe, expect, test } from "@jest/globals";
import fs from "fs";
import path from "path";
import {
  digest,
  NarrativeError,
  resultSchema,
  validateImport,
  validateResults,
} from "../../src/routes/delphi/narrativeContract";

const dir = path.join(__dirname, "..", "fixtures", "narrative-import");
const cases = JSON.parse(fs.readFileSync(path.join(dir, "cases.json"), "utf8"));
const schema = JSON.parse(
  fs.readFileSync(path.join(dir, "schema.json"), "utf8")
);

function expand(value: any): any {
  if (Array.isArray(value)) return value.map(expand);
  if (value !== null && typeof value === "object") {
    if ("$repeat" in value) return value.$repeat.repeat(value.times);
    if ("$fill" in value)
      return Array.from({ length: value.times }, () => expand(value.$fill));
    return Object.fromEntries(
      Object.entries(value).map(([k, v]) => [k, expand(v)])
    );
  }
  return value;
}

function at(value: any, steps: any[]): any {
  return steps.reduce((v, step) => v[step], value);
}

function body(c: any): any {
  if ("raw" in c) return JSON.parse(c.raw);
  const value = "body" in c ? expand(c.body) : expand(cases.base);
  for (const [steps, v] of c.set ?? []) {
    at(value, steps.slice(0, -1))[steps[steps.length - 1]] = expand(v);
  }
  if (c.delete) {
    const parent = at(value, c.delete.slice(0, -1));
    const key = c.delete[c.delete.length - 1];
    expect(Object.hasOwn(parent, key)).toBe(true);
    delete parent[key];
  }
  return value;
}

function verdict(run: () => void): string {
  try {
    run();
    return "accepted";
  } catch (e) {
    if (e instanceof NarrativeError) return "refused";
    throw e;
  }
}

const named = (list: any[]) => list.map((c) => [c.name, c]);

describe("narrative import v1, the bodies shared with the Rust contract", () => {
  test("the committed schema is the TypeScript schema", () => {
    expect(schema).toEqual(resultSchema);
  });
  test.each(named(cases.accepted))("accepts %s", (_name, c) => {
    expect(verdict(() => validateImport(body(c)))).toBe("accepted");
  });
  test.each(named(cases.refused))("refuses %s", (_name, c) => {
    expect(verdict(() => validateImport(body(c)))).toBe("refused");
  });
  test.each(named(cases.rust_stricter))(
    "accepts %s, which Rust refuses",
    (_name, c) => {
      expect(verdict(() => validateImport(body(c)))).toBe("accepted");
    }
  );
  test.each(named(cases.results_checks))("results: %s", (_name, c) => {
    const value = body(c);
    validateImport(value);
    expect(verdict(() => validateResults(value, c.exported))).toBe(c.verdict);
  });
  test.each(named(cases.digest_cases))("digest of %s", (_name, c) => {
    expect(digest(c.value)).toBe(c.sha256);
  });
});
