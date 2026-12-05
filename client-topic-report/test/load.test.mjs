import { test } from "node:test";
import assert from "node:assert/strict";
import { addresses, answerToState, fromAddress, readPlaces, readReport, TEXT } from "../src/load.js";
import { fixture } from "./fixtures.mjs";

const answer = (status, body) => async () => ({ status, json: async () => body });

test("the address names the report and what to show of it", () => {
  assert.deepEqual(fromAddress("/report_polis2_beta/r2abc"), { reportId: "r2abc", view: "report", topic: null });
  assert.deepEqual(fromAddress("/report_polis2_beta/r2abc/"), { reportId: "r2abc", view: "report", topic: null });
  assert.deepEqual(fromAddress("/report_polis2_beta/r2abc/how"), { reportId: "r2abc", view: "how", topic: null });
  assert.deepEqual(fromAddress("/report_polis2_beta/r2abc/statement/0_16"), { reportId: "r2abc", view: "statement", topic: "0_16" });
  assert.deepEqual(fromAddress("/report_polis2_beta/r2abc/statement/<b>"), { reportId: "r2abc", view: "report", topic: null });
  assert.equal(fromAddress("/report_polis2_beta/").reportId, null);
  assert.equal(fromAddress("/topicStats/r2abc").reportId, null);
  for (const suffix of ["", "/", "/how", "/statement/0_16"]) {
    assert.equal(fromAddress(`/conversationReport/r2abc${suffix}`).reportId, null);
  }
  const links = addresses("r2abc");
  assert.equal(links.report, "/report_polis2_beta/r2abc");
  assert.equal(links.how, "/report_polis2_beta/r2abc/how");
  assert.equal(links.statement("1_2"), "/report_polis2_beta/r2abc/statement/1_2");
  assert.equal(fromAddress(links.statement("1_2")).topic, "1_2");
  assert.equal(fromAddress(links.how).view, "how");
});

test("the report is asked for once, by its id alone, with no credential", async () => {
  const asked = [];
  const doc = fixture("three-groups.report");
  const got = await readReport(async (url, init) => {
    asked.push([url, init]);
    return { status: 200, json: async () => doc };
  }, "r2abc");
  assert.equal(got.doc, doc);
  assert.equal(asked.length, 1);
  assert.equal(asked[0][0], "/api/v3/delphi/topicReport?report_id=r2abc");
  assert.equal(asked[0][1].credentials, "omit");
  assert.deepEqual(Object.keys(asked[0][1].headers), ["Accept"]);
});

test("every other answer is one plain line", async () => {
  assert.deepEqual(await readReport(answer(200, { status: "success", reason: "not_stored" }), "r2abc"), { text: TEXT.none });
  assert.deepEqual(await readReport(answer(200, { schema: "polis-topic-report/2" }), "r2abc"), { text: TEXT.failed });
  assert.deepEqual(await readReport(answer(404, { status: "error", message: "Could not find conversation for report_id" }), "r2abc"), { text: TEXT.noReport });
  assert.deepEqual(answerToState(422, { message: "polis_err_topic_report_too_large" }), { text: TEXT.tooLarge });
  assert.deepEqual(answerToState(500, { message: "polis_err_topic_report_unreadable" }), { text: TEXT.unreadable });
  assert.deepEqual(answerToState(503, { message: "polis_err_topic_report_busy" }), { text: TEXT.busy });
  assert.deepEqual(answerToState(500, null), { text: TEXT.failed });
  assert.deepEqual(
    await readReport(async () => {
      throw new TypeError("network");
    }, "r2abc"),
    { text: TEXT.failed },
  );
  assert.deepEqual(await readReport(answer(200, {}), null), { text: TEXT.noReport });
});

test("a busy route is asked again, twice, each later than the last, and no other answer is", async () => {
  const run = async (statuses) => {
    const waited = [];
    let asked = 0;
    const doc = fixture("three-groups.report");
    const got = await readReport(
      async () => {
        const status = statuses[Math.min(asked++, statuses.length - 1)];
        return { status, json: async () => (status === 200 ? doc : { status: "error", message: "polis_err_topic_report_busy" }) };
      },
      "r2abc",
      async (ms) => waited.push(ms),
    );
    return { got, asked, waited };
  };
  const recovered = await run([503, 200]);
  assert.ok(recovered.got.doc && recovered.asked === 2);
  const busy = await run([503]);
  assert.deepEqual(busy.got, { text: TEXT.busy });
  assert.equal(busy.asked, 3);
  assert.ok(busy.waited[0] >= 1000 && busy.waited[0] < 2000 && busy.waited[1] >= 3000 && busy.waited[1] < 6000, String(busy.waited));
  for (const status of [200, 404, 422, 500]) assert.equal((await run([status])).asked, 1);
});

test("with the route switched off (Node's own 404, not JSON) there is no report yet", async () => {
  const node404 = async () => ({
    status: 404,
    json: async () => {
      throw new SyntaxError("Not Found");
    },
  });
  assert.deepEqual(await readReport(node404, "r2abc"), { text: TEXT.none });
});

test("the places on the map are those of the report's own run; without them there are none", async () => {
  const asked = [];
  const places = await readPlaces(
    async (url) => {
      asked.push(url);
      return { status: 200, json: async () => ({ points: { id: [3, null, 5], x: [1, 2, 3], y: [4, 5, 6] } }) };
    },
    "r2abc",
    "job-1",
  );
  assert.deepEqual(asked, ["/api/v3/delphi/topicMap?report_id=r2abc&job_id=job-1"]);
  assert.deepEqual([...places], [[3, [1, 4]], [5, [3, 6]]]); // a comment held back has no id
  assert.equal(await readPlaces(answer(404, null), "r2abc", "job-1"), null);
  assert.equal(await readPlaces(answer(200, { reason: "not_stored" }), "r2abc", "job-1"), null);
});
