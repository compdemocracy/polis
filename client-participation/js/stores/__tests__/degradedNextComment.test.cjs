const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const test = require("node:test");
const VoteConvention = require("../../util/voteConvention");

// A vote reply from the Rust vote writer can say the vote was stored but the
// next comment was not picked in time: followOn.nextComment "degraded". The
// store then asks GET nextComment once. A reply from Node never carries
// followOn, so with Node nothing changes. The factory is the real store; the
// transport, event bus and jQuery are doubles (as in polis.test.cjs).

const followOn = (nextComment) => ({ star: "absent", nextComment, notifications: "best_effort" });
const receipt = { tid: 2, vote: VoteConvention.WIRE_AGREE, created: "1", replayed: false };

// A rejected request the store never observes leaves no unhandled rejection.
function failing() {
  const thenable = {
    then(ok, bad) {
      if (!bad) return thenable;
      return Promise.resolve().then(() => bad({ status: 500 }));
    }
  };
  return thenable;
}

function fixture({ language = "" } = {}) {
  const calls = [];
  const replies = [];
  const transport = (method) => (url, body) => {
    calls.push({ method, url, body: JSON.parse(JSON.stringify(body)) });
    const next = replies.shift();
    if (next === FAIL) return failing();
    return Promise.resolve(next === undefined ? {} : next);
  };
  const dependencies = {
    "../eventBus": { pidChange: "pid", on() {}, trigger() {} },
    deepcopy: () => {
      throw new Error("unexpected geometry");
    },
    "../util/postMessageUtils": {},
    "../util/preloadHelper": {},
    "../util/utils": {
      isDemoMode: () => false,
      uiLanguage: () => language,
      getBestTranslation: (rows, lang) => rows.find((row) => row.lang === lang)
    },
    "../util/voteConvention": VoteConvention,
    "../util/net": { polisPost: transport("POST"), polisPut: transport("PUT"), polisGet: transport("GET") },
    "../util/polisStorage": { setJwtToken() {} },
    jquery: {
      extend: Object.assign,
      Callbacks: () => ({ add() {}, remove() {} }),
      Deferred: () => {
        let value;
        const d = {
          resolve(v) {
            value = v;
            return d;
          },
          promise: () => Promise.resolve(value)
        };
        return d;
      }
    },
    lodash: { isUndefined: (value) => value === undefined, isNumber: (value) => typeof value === "number" },
    "../3rdparty/d3.v4.min": {}
  };
  const votes = { models: [], map: () => [], add() {} };
  const module = { exports: {} };
  const filename = path.join(__dirname, "../polis.js");
  vm.runInNewContext(
    fs.readFileSync(filename, "utf8"),
    {
      module,
      window: {},
      console: { log() {}, error() {} },
      require(name) {
        assert.ok(Object.hasOwn(dependencies, name), name);
        return dependencies[name];
      }
    },
    { filename }
  );
  const store = module.exports({ conversation_id: "7Public", votesByMe: votes, logger: { error() {} } });
  return { store, calls, replies };
}
const FAIL = Symbol("fail");
const routes = (f) => f.calls.map((call) => call.method + " " + call.url);

test("a Node reply with no next comment is unchanged: no second request", async () => {
  const f = fixture();
  const reply = { currentPid: 4 };
  f.replies.push(reply);
  const result = await f.store.agree(2);
  assert.equal(result, reply);
  assert.equal(result.nextComment, undefined);
  assert.deepEqual(routes(f), ["POST api/v3/votes"]);
});

test("a Node reply with a next comment is unchanged: no second request", async () => {
  const f = fixture();
  const reply = { currentPid: 4, nextComment: { tid: 3, txt: "Node next", created: "1" } };
  f.replies.push(reply);
  assert.equal(await f.store.agree(2), reply);
  assert.deepEqual(routes(f), ["POST api/v3/votes"]);
});

test("a Rust reply with nothing left (absent) shows the end: no second request", async () => {
  const f = fixture();
  const reply = { currentPid: 4, vote: receipt, followOn: followOn("absent") };
  f.replies.push(reply);
  const result = await f.store.agree(2);
  assert.equal(result.nextComment, undefined);
  assert.deepEqual(routes(f), ["POST api/v3/votes"]);
});

test("a degraded Rust reply asks for the next comment once, without the voted one, as the new participant", async () => {
  const f = fixture();
  const reply = { currentPid: 8, vote: receipt, followOn: followOn("degraded") };
  const next = { tid: 5, txt: "Fetched again", created: "2", remaining: 3, total: 9 };
  f.replies.push(reply, next);
  const result = await f.store.agree(2);
  assert.equal(result, reply);
  assert.equal(result.nextComment, next);
  assert.deepEqual(routes(f), ["POST api/v3/votes", "GET api/v3/nextComment"]);
  assert.deepEqual(f.calls[1].body, {
    not_voted_by_pid: 8,
    limit: 1,
    conversation_id: "7Public",
    without: [2]
  });
  assert.equal(f.store.unvotedCommentsExist(), true);
});

test("a degraded reply whose fetch finds nothing leaves the end screen", async () => {
  const f = fixture();
  f.replies.push({ currentPid: 8, vote: receipt, followOn: followOn("degraded") }, {});
  const result = await f.store.pass(2);
  assert.equal(result.nextComment, undefined);
  assert.equal(f.calls.length, 2);
});

test("a degraded reply whose fetch fails still resolves the vote, with no next comment", async () => {
  const f = fixture();
  const reply = { currentPid: 8, vote: receipt, followOn: followOn("degraded") };
  f.replies.push(reply, FAIL);
  const result = await f.store.disagree(2);
  assert.equal(result, reply);
  assert.equal(result.nextComment, undefined);
  assert.equal(f.calls.length, 2);
});

test("a fetched next comment gets the same translation choice as one in a vote reply", async () => {
  const f = fixture({ language: "fr" });
  const translation = { lang: "fr", txt: "Public" };
  f.replies.push(
    { currentPid: 8, vote: receipt, followOn: followOn("degraded") },
    { tid: 5, txt: "Public", created: "2", translations: [{ lang: "en" }, translation] }
  );
  const result = await f.store.agree(2);
  assert.equal(result.nextComment.translations, translation);
  assert.equal(f.calls[1].body.lang, "fr");
});
