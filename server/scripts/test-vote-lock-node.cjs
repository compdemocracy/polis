/* eslint-disable no-console, no-restricted-properties -- This test sets the environment before the server loads and prints failure details. */
// Node control for a changed vote behind a row lock. Run from server in an
// isolated network with a disposable migrated PostgreSQL 17 on loopback.
// Install the older database shape before migrating the json database.
// Usage: TEST_VOTE_WRITER=... node scripts/test-vote-lock-node.cjs jsonb 45409 all
// Optional TEST_VOTE_BASELINE points at the unmodified binary.
const assert = require("node:assert/strict");
const { generateKeyPairSync, randomUUID } = require("node:crypto");
const { once } = require("node:events");
const { setTimeout: delay } = require("node:timers/promises");
const { Client } = require("pg");

const shape = process.argv[2];
assert.ok(["jsonb", "json"].includes(shape));
const database = shape === "jsonb" ? "slot_test" : "slot_json_test";
const { spawn, fork } = require("node:child_process");
const net = require("node:net");
const host = "127.0.0.1";
const base = Number(process.argv[3]);
assert.ok(Number.isInteger(base) && base > 1024 && base + 6 < 49152);
const dsn = (port) => `postgresql://postgres@${host}:${port}/${database}?sslmode=disable`;
const url = dsn(base);
const node = base + 1,
  a = base + 2,
  b = base + 3;
const child = process.argv[4] === "express";
const keys = !child && generateKeyPairSync("rsa", { modulusLength: 2048 });
Object.assign(process.env, {
  DATABASE_URL: dsn(base + 4),
  READ_ONLY_DATABASE_URL: dsn(base + 4),
  DATABASE_SSL: "false",
  JWT_PRIVATE_KEY: child
    ? process.env.JWT_PRIVATE_KEY
    : keys.privateKey.export({ type: "pkcs8", format: "pem" }),
  JWT_PUBLIC_KEY: child
    ? process.env.JWT_PUBLIC_KEY
    : keys.publicKey.export({ type: "spki", format: "pem" }),
  POLIS_JWT_ISSUER: "https://issuer.invalid/",
  POLIS_JWT_AUDIENCE: "participants",
  JWKS_URI: "http://127.0.0.1:45407/unused",
  MATH_ENV: "test",
  NODE_ENV: "test",
  TESTING: "true",
  DEV_MODE: "false",
  AWS_EC2_METADATA_DISABLED: "true",
  SHOULD_USE_TRANSLATION_API: "false",
  TOPICAL_COMMENT_RATIO: "0",
});
require("ts-node/register/transpile-only");

const { issueAnonymousJWT } = require("../src/auth/anonymous-jwt");
const { semanticToWire, storageToSemantic } = require("../src/votes/convention");

// A plain PostgreSQL proxy. Match complete frames, including fragmented
// reads. The Node INSERT commits implicitly. Lose its result after Ready,
// or lose the explicit writer's COMMIT result after CommandComplete.
function proxy(port) {
  const evidence = { aborts: 0, commits: 0, inserts: 0, faults: 0 };
  const server = net.createServer((client) => {
    const upstream = net.connect(base, host);
    const close = () => {
      client.destroy();
      upstream.destroy();
    };
    for (const socket of [client, upstream]) {
      socket.setNoDelay();
      socket.on("error", close).on("close", close);
    }
    let writing = false;
    function pipe(from, to, startup) {
      let buf = Buffer.alloc(0),
        losing = false;
      from.on("data", (chunk) => {
        buf = Buffer.concat([buf, chunk]);
        while (buf.length >= 5) {
          const size = buf.readUInt32BE(startup ? 0 : 1) + (startup ? 0 : 1);
          if (buf.length < size) return;
          const frame = buf.subarray(0, size);
          buf = buf.subarray(size);
          const type = startup ? "" : String.fromCharCode(frame[0]);
          startup = false;
          const text = frame.toString("utf8", 5);
          const command = type === "C" && text.replaceAll("\0", "");
          if (type === "P") {
            writing = /\0insert into votes\s*\(/i.test(text);
            if (writing) evidence.inserts++;
          }
          if (command === "ROLLBACK") evidence.aborts++;
          if (command === "COMMIT") evidence.commits++;
          const fault = evidence.arm;
          if (fault === "insert" && writing && command === "INSERT 0 1") losing = true;
          if (
            (losing && type === "Z") ||
            (fault === "rollback" && command === "ROLLBACK") ||
            (fault === "ack" && command === "COMMIT") ||
            (fault === "stall" && command === "COMMIT") ||
            ((fault === "before" || fault === "holdCommit") &&
              type === "Q" &&
              text.startsWith("COMMIT"))
          ) {
            evidence.arm = null;
            evidence.faults++;
            if (fault === "stall" || fault === "holdCommit") {
              from.pause();
              return;
            }
            return close();
          }
          if (!losing) to.write(frame);
        }
      });
    }
    pipe(client, upstream, true);
    pipe(upstream, client, false);
  });
  server.listen(port, host);
  return { server, evidence };
}

const children = new Map();
async function until(predicate, timeout = 3000) {
  const start = performance.now();
  for (;;) {
    const result = await predicate();
    if (result) return result;
    assert.ok(performance.now() - start < timeout, "event missing: " + predicate);
    await delay(5);
  }
}
async function start(port, code, wait = true) {
  const proc =
    port === node
      ? fork(__filename, [shape, String(base), "express"], { silent: true })
      : spawn(process.env.TEST_VOTE_WRITER, [], {
          env: {
            NODE_ENV: "production",
            TZ: "UTC",
            MATH_ENV: "test",
            POLIS_API_DB_TRANSPORT: "loopback",
            POLIS_API_LISTEN: host + ":" + port,
            DATABASE_URL: url,
            POLIS_API_DATABASE_URL: url,
            POLIS_API_POST_VOTES: "1",
            POLIS_API_POST_VOTES_CONVERSATIONS: code,
            POLIS_API_POST_VOTES_WAIT: wait ? "1" : "0",
            POLIS_API_POST_VOTES_IDENTITY_NO_WRITE: "1",
            POLIS_API_POST_VOTES_DATABASE_URL: port === a ? dsn(base + 5) : url,
            POLIS_API_COMMENT_READS: "1",
            POLIS_API_COMMENTS_DATABASE_URL: url,
            POLIS_API_NEXT_COMMENT_READS: "1",
            POLIS_API_NEXT_COMMENT_DATABASE_URL: url,
            TOPICAL_COMMENT_RATIO: "0",
            SHOULD_USE_TRANSLATION_API: "false",
            JWT_PUBLIC_KEY: process.env.JWT_PUBLIC_KEY,
            POLIS_JWT_ISSUER: process.env.POLIS_JWT_ISSUER,
            POLIS_JWT_AUDIENCE: process.env.POLIS_JWT_AUDIENCE,
          },
        });
  const state = { proc, exit: once(proc, "exit"), log: "" };
  children.set(port, state);
  proc.stdout.resume();
  proc.stderr.on("data", (data) => {
    state.log += data;
  });
  if (port === node) await once(proc, "message", { signal: AbortSignal.timeout(15000) });
  else
    await until(() => {
      assert.equal(proc.exitCode, null, state.log.slice(0, 500));
      return state.log.includes("polis_api_listening");
    });
}
async function stop(port, signal = "SIGTERM") {
  const state = children.get(port);
  assert.ok(state.proc.kill(signal));
  const result = await state.exit;
  children.delete(port);
  if (port !== node && signal === "SIGTERM") {
    assert.deepEqual(result, [0, null]);
    const line = state.log.split("\n").find((s) => s.includes('"polis_api_stopped"'));
    const report = JSON.parse(line);
    assert.ok(report.drained && !report.dispatches && !report.requests && report.ms < 14500);
    return report.ms;
  }
  return result;
}

const db = new Client({ connectionString: url });
const holder = new Client({ connectionString: url });
const one = async (sql, args) => (await db.query(sql, args)).rows[0];
const code = "2" + randomUUID().replaceAll("-", "");
const endpoint = (port) => "http://" + host + ":" + port + "/api/v3/";
let zid, tid;
async function setup() {
  const { uid } = await one("INSERT INTO users DEFAULT VALUES RETURNING uid");
  ({ zid } = await one(
    "INSERT INTO conversations(owner,is_active) VALUES ($1,true) RETURNING zid",
    [uid]
  ));
  await db.query("INSERT INTO zinvites(zid,zinvite) VALUES ($1,$2)", [zid, code]);
  const { pid } = await add(uid);
  ({ tid } = await one(
    "INSERT INTO comments(zid,pid,uid,txt) VALUES ($1,$2,$3,'Test comment') RETURNING tid",
    [zid, pid, uid]
  ));
  const { kind } = await one(
    `INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick)
     VALUES ($1,'test',$2,0,0) RETURNING pg_typeof(data)::text AS kind`,
    [zid, JSON.stringify({ "comment-priorities": { [tid]: 2 } })]
  );
  assert.equal(kind, shape);
}
const add = (uid) =>
  one("INSERT INTO participants(zid,uid) VALUES ($1,$2) RETURNING pid", [zid, uid]);
const where = "WHERE zid=$1 AND pid=$2 AND tid=$3";
async function ballot() {
  const { uid } = await one("INSERT INTO users DEFAULT VALUES RETURNING uid");
  const { pid } = await add(uid);
  const token = issueAnonymousJWT(code, uid, pid);
  const args = [zid, pid, tid];
  async function post(
    port,
    choice,
    expected = 200,
    extra = {},
    signal = AbortSignal.timeout(10000)
  ) {
    const response = await fetch(endpoint(port) + "votes", {
      method: "POST",
      redirect: "error",
      signal,
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer " + token,
        "X-Forwarded-Proto": "https",
        Connection: "close",
      },
      body: JSON.stringify({ conversation_id: code, tid, vote: semanticToWire(choice), ...extra }),
    });
    const status = response.status;
    assert.equal(status, expected, "port " + port + " status " + status);
    const marker = response.headers.get("X-Polis-Vote-Dispatch");
    assert.equal(marker, status === 502 ? "not-started" : null);
    if (status === 502) {
      await response.text();
      return { status };
    }
    const body = await response.json();
    if (status === 200) {
      assert.equal(body.currentPid, pid);
      if (port !== node) assert.equal(body.vote.vote, semanticToWire(choice));
    } else if (status === 202) assert.equal(body.acceptance, "unknown");
    return { status, replayed: body.vote?.replayed, star: body.followOn?.star };
  }
  async function read() {
    const choices = async (sql) =>
      (await db.query(sql, args)).rows.map((r) => storageToSemantic(r.vote));
    return {
      history: await choices("SELECT vote FROM votes " + where + " ORDER BY created,ctid"),
      latest: await choices("SELECT vote FROM votes_latest_unique " + where),
    };
  }
  async function check(...history) {
    const state = await read();
    assert.deepEqual(state, { history, latest: history.slice(Math.max(0, history.length - 1)) });
    return state;
  }
  async function lock() {
    const row = await holder.query(
      "SELECT vote FROM votes_latest_unique " + where + " FOR UPDATE",
      args
    );
    assert.equal(row.rowCount, 1);
  }
  return { post, read, check, lock };
}

async function blocked() {
  const rows = await db.query(
    `SELECT pid FROM pg_stat_activity
     WHERE datname=current_database() AND wait_event_type='Lock'
       AND $1 = ANY(pg_blocking_pids(pid))
       AND (query ILIKE 'INSERT INTO votes%' OR query ILIKE '%votes_latest_unique%for update%')`,
    [holder.processID]
  );
  assert.ok(rows.rowCount <= 1);
  return rows.rows[0]?.pid;
}
let rust, express;
function report(test, values) {
  console.log(test, JSON.stringify({ shape, ...values }));
}
async function held(port, holdMs, from = "agree", to = "disagree") {
  const x = await ballot();
  await x.post(port, from);
  await x.check(from);
  const aborts = rust.aborts,
    calls = express.inserts;
  await holder.query("BEGIN");
  await x.lock();
  const start = performance.now();
  const expired = port !== node && holdMs === 8800;
  const change = x
    .post(port, to, expired ? 500 : 200)
    .then((r) => ({ ...r, elapsedMs: Math.ceil(performance.now() - start) }));
  const waiter = await until(blocked);
  const lockedAt = performance.now();
  await delay(holdMs);
  assert.equal(await blocked(), expired ? undefined : waiter);
  await x.check(from);
  const blockedMs = Math.floor(performance.now() - lockedAt);
  await holder.query("ROLLBACK");
  const result = await change;
  assert.ok(result.elapsedMs < (port === node ? 10000 : 9000));
  if (port === a) {
    assert.equal(rust.aborts - aborts, expired ? 2 : 1);
    assert.equal(express.inserts, calls);
  }
  const state = expired ? await x.check(from) : await x.check(from, to);
  report(port === node ? "NODE_CONTROL" : "RUST", { holdMs, blockedMs, ...result, ...state });
}

async function browserLimit(port) {
  const x = await ballot();
  await x.post(port, "agree");
  await holder.query("BEGIN");
  await x.lock();
  const start = performance.now();
  const answer = x
    .post(port, "disagree", port === node ? 200 : 500)
    .then(
      (r) => r.status,
      (e) => {
        assert.equal(e.name, "TimeoutError");
        return e.name;
      }
    )
    .then((status) => ({ status, elapsedMs: Math.ceil(performance.now() - start) }));
  await until(blocked);
  await delay(10100);
  const result = await answer;
  assert.equal(result.status, port === node ? "TimeoutError" : 500);
  await holder.query("ROLLBACK");
  if (port === node) await until(async () => (await x.read()).history.length === 2);
  const state = port === node ? await x.check("agree", "disagree") : await x.check("agree");
  report("BROWSER_LIMIT", { control: port === node, ...result, ...state });
}

async function original() {
  await stop(a);
  const writer = process.env.TEST_VOTE_WRITER;
  process.env.TEST_VOTE_WRITER = process.env.TEST_VOTE_BASELINE;
  await start(a, code);
  const x = await ballot();
  await x.post(a, "agree");
  await holder.query("BEGIN");
  await x.lock();
  const started = performance.now();
  const change = x.post(a, "disagree", 500).then((r) => ({
    ...r,
    elapsedMs: Math.ceil(performance.now() - started),
  }));
  await until(blocked);
  await delay(600);
  const answer = await change;
  assert.ok(answer.elapsedMs < 600);
  await holder.query("ROLLBACK");
  report("ORIGINAL", { ...answer, ...(await x.check("agree")) });
  await stop(a);
  process.env.TEST_VOTE_WRITER = writer;
  await start(a, code);
}

async function capacity(n, hot = false) {
  const free = await Promise.all(Array.from({ length: 12 }, ballot));
  const keys = await Promise.all(Array.from({ length: hot ? 1 : n }, ballot));
  for (const x of [free[0], ...keys]) await x.post(a, "agree");
  await holder.query("BEGIN");
  for (const x of keys) await x.lock();
  const { aborts } = rust;
  const calls = express.inserts;
  const waiting = Array.from({ length: n }, (_, i) => keys[i % keys.length].post(a, "disagree"));
  const waiter = await until(blocked);
  const start = performance.now();
  // Every fast attempt has rolled back. Only one transaction still holds
  // an append connection. Other queued votes cannot occupy the other three.
  await until(() => rust.aborts - aborts === n);
  const { active } = await one(`SELECT count(*)::int active FROM pg_stat_activity
    WHERE datname=current_database() AND application_name='polis-api-post-votes/1'
    AND xact_start IS NOT NULL`);
  assert.equal(active, 1);
  const sample = performance.now();
  const reads = ["comments", "nextComment"].flatMap((path) =>
    Array.from({ length: 2 }, async () => {
      for (let i = 0; i < 3; i++) {
        const response = await fetch(endpoint(a) + path + "?conversation_id=" + code, {
          headers: { "X-Forwarded-Proto": "https" },
        });
        assert.equal(response.status, 200, path);
        const body = await response.json();
        assert.equal((path === "comments" ? body[0] : body).tid, tid);
      }
    })
  );
  const times = await Promise.all(
    free.map(async (x, i) => {
      await x.post(a, i ? "agree" : "disagree");
      const elapsed = Math.ceil(performance.now() - sample);
      if (i) await x.check("agree");
      else await x.check("agree", "disagree");
      return elapsed;
    })
  );
  await Promise.all(reads);
  const elapsed = performance.now() - start;
  if (n <= 24) assert.ok(elapsed < 600, "missed the short hold: " + elapsed);
  await delay(Math.max(0, 600 - elapsed));
  assert.equal(await blocked(), waiter);
  await holder.query("ROLLBACK");
  const answers = await Promise.all(waiting);
  const fresh = answers.filter((answer) => !answer.replayed).length;
  assert.equal(fresh, keys.length);
  for (const x of keys) await x.check("agree", "disagree");
  assert.equal(express.inserts, calls);
  report("CAPACITY", {
    n,
    hot,
    fresh,
    active,
    fastAborts: n,
    changedMs: times[0],
    firstNewMs: times[1],
    maxMs: Math.max(...times),
    reads: 3 * reads.length,
  });
}

async function retry(control, mode) {
  const x = await ballot();
  const first = control ? node : a;
  await x.post(first, "agree");
  const proxy = control ? express : rust;
  const { faults, inserts } = proxy;
  proxy.arm = control ? "insert" : "ack";
  let lost;
  try {
    lost = await x.post(first, "disagree", control ? 500 : 202);
  } catch (error) {
    if (!control || error.cause?.code !== "UND_ERR_SOCKET") throw error;
    const state = children.get(node);
    const [exit] = await state.exit;
    assert.equal(exit, 1);
    children.delete(node);
    lost = { status: "closed, exit 1" };
    await start(node);
  }
  assert.equal(proxy.faults, faults + 1);
  await x.check("agree", "disagree");
  await delay(300);
  if (mode === "intervening") await x.post(control ? node : b, "pass");
  let target = control || mode === "withdrawn" ? node : b;
  let admission;
  if (mode === "admission") {
    await holder.query("BEGIN; LOCK TABLE math_main IN ACCESS EXCLUSIVE MODE");
    if (!control) {
      admission = (await x.post(b, "disagree", 502)).status;
      target = node;
    }
    await holder.query("ROLLBACK");
  }
  const locked = typeof mode === "number";
  if (locked) {
    await holder.query("BEGIN");
    await x.lock();
  }
  const again = x.post(target, "disagree");
  if (locked) {
    await until(blocked);
    await delay(mode);
    await holder.query("ROLLBACK");
  }
  const result = await again;
  const expected = ["agree", "disagree"];
  if (mode === "intervening") expected.push("pass");
  if (target === node || mode === "intervening") expected.push("disagree");
  else assert.equal(result.replayed, true);
  const state = await x.check(...expected);
  assert.equal(proxy.inserts - inserts, control ? expected.length - 1 : 1);
  report("RETRY", {
    control,
    mode,
    lost: lost.status,
    admission,
    ...result,
    attempts: proxy.inserts - inserts,
    ...state,
  });
}

async function faults() {
  // Obstruct the first statement, before the explicit row lock.
  const fresh = await ballot();
  await holder.query("BEGIN; LOCK TABLE votes_latest_unique IN SHARE MODE");
  const aborts = rust.aborts;
  const write = fresh.post(a, "agree");
  await until(() => rust.aborts === aborts + 1);
  await until(blocked);
  await delay(600);
  await holder.query("ROLLBACK");
  report("TABLE_LOCK", { ...(await write), ...(await fresh.check("agree")) });
  for (const fault of ["rollback", "before", "holdCommit", "stall"]) {
    const x = await ballot();
    await x.post(a, "agree");
    const before = { ...rust };
    if (fault === "rollback") {
      await holder.query("BEGIN");
      await x.lock();
    }
    rust.arm = fault;
    const result = await x.post(a, "disagree", 202);
    assert.equal(rust.faults, before.faults + 1);
    if (fault === "rollback") await holder.query("ROLLBACK");
    assert.equal(rust.inserts - before.inserts, fault === "rollback" ? 0 : 1);
    const state = fault === "stall" ? await x.check("agree", "disagree") : await x.check("agree");
    report("FAULT", { fault, ...result, ...state });
    await x.post(b, "disagree");
    await x.check("agree", "disagree");
    await x.post(a, "pass");
  }
  for (const fault of ["deferred", "statement", "fatal", "star"]) {
    const table = fault === "star" ? "stars" : "votes";
    const when =
      fault === "deferred"
        ? "CONSTRAINT TRIGGER fault AFTER INSERT ON votes DEFERRABLE INITIALLY DEFERRED"
        : "TRIGGER fault BEFORE INSERT ON " + table;
    const sql =
      fault === "fatal"
        ? "PERFORM pg_terminate_backend(pg_backend_pid());"
        : "RAISE EXCEPTION 'test error' USING ERRCODE='" +
          (fault === "statement" ? "XX000" : "55P03") +
          "';";
    const x = await ballot();
    const before = rust.inserts;
    await db.query(`CREATE FUNCTION inject_fault() RETURNS trigger LANGUAGE plpgsql AS $$
       BEGIN ${sql} RETURN NEW; END $$; CREATE ${when} FOR EACH ROW EXECUTE FUNCTION inject_fault()`);
    try {
      const result = await x.post(
        a,
        "agree",
        fault === "star" ? 200 : fault === "statement" ? 500 : 202,
        fault === "star" ? { starred: true } : {}
      );
      assert.equal(rust.inserts - before, 1);
      if (fault === "star") assert.equal(result.star, "degraded");
      const state = fault === "star" ? await x.check("agree") : await x.check();
      report("FAULT", { fault, ...result, ...state });
    } finally {
      await db.query(`DROP TRIGGER fault ON ${table}; DROP FUNCTION inject_fault()`);
    }
  }
}

async function stopping(port, count, signal, disconnect = false) {
  const client = new AbortController();
  const keys = await Promise.all(Array.from({ length: count }, ballot));
  for (const x of keys) await x.post(port, "agree");
  await holder.query("BEGIN");
  for (const x of keys) await x.lock();
  const { aborts } = rust;
  const replies = Promise.allSettled(
    keys.map((x) => x.post(port, "disagree", 200, {}, client.signal))
  );
  if (port !== node) {
    await until(blocked);
    await until(() => rust.aborts - aborts === count);
  } else {
    await until(
      async () =>
        (
          await one(
            `SELECT count(*)::int n FROM pg_stat_activity
      WHERE $1=ANY(pg_blocking_pids(pid))`,
            [holder.processID]
          )
        ).n === count
    );
  }
  if (disconnect) client.abort();
  const exit = stop(port, signal);
  await delay(600);
  await holder.query("ROLLBACK");
  const result = await exit;
  const answers = await replies;
  const graceful = port !== node && signal === "SIGTERM";
  if (graceful && !disconnect) assert.ok(answers.every((r) => r.value?.status === 200));
  else assert.ok(answers.every((r) => r.status === "rejected"));
  await start(port, code);
  const states = [];
  for (const x of keys) {
    if (port === node) states.push(await x.check("agree", "disagree"));
    else states.push(graceful ? await x.check("agree", "disagree") : await x.check("agree"));
  }
  report("STOP", {
    control: port === node,
    count,
    signal,
    disconnect,
    result,
    answers: answers.map((r) => r.value?.status ?? "closed"),
    states,
  });
}

async function main() {
  if (child) {
    const { default: app, appReady } = require("../app");
    await appReady;
    await once(app.listen(node, host), "listening");
    process.send("ready");
    return;
  }
  const np = proxy(base + 4),
    rp = proxy(base + 5);
  express = np.evidence;
  rust = rp.evidence;
  await db.connect();
  await holder.connect();
  await setup();
  await start(node);
  await start(a, code);
  await start(b, code);
  const part = process.argv[4] || "all";
  assert.ok(
    ["all", "capacity", "faults", "retry", "stop", "holds", "death", "browser"].includes(part)
  );
  const run = (name) => part === "all" || part === name;
  if (run("capacity")) {
    await capacity(4, true);
    for (const n of [4, 24, 144]) await capacity(n);
  }
  if (run("retry")) {
    for (const mode of ["free", 200, 600, 1000, "admission", "withdrawn", "intervening"]) {
      for (const control of [false, true]) await retry(control, mode);
    }
  }
  if (run("faults")) await faults();
  if (run("stop")) {
    for (const port of [a, node]) {
      await stopping(port, 1, "SIGTERM", true);
      for (const count of [1, 2]) await stopping(port, count, "SIGTERM");
    }
  }
  if (run("holds")) {
    if (process.env.TEST_VOTE_BASELINE) await original();
    await held(a, 2200, "agree", "pass");
    await stop(a);
    await start(a, code, false);
    await held(a, 1300, "disagree", "agree");
    await stop(a);
    await start(a, code);
    for (const ms of [600, 5500, 8500, 8800]) {
      await held(a, ms);
      await held(node, ms);
    }
  }
  if (run("browser")) for (const port of [a, node]) await browserLimit(port);
  if (run("death")) for (const port of [node, a]) await stopping(port, 1, "SIGKILL");
  await stop(a);
  await stop(b);
  await stop(node);
  report("DONE", { part });
}
let finishing = false;
async function finish(error) {
  if (finishing) return;
  finishing = true;
  if (error) {
    console.error(error.stack, error.cause?.code, { rust, express });
    for (const [port, { proc, log }] of children)
      console.error(port, proc.exitCode, log.match(/(?:Error|Exception): [a-zA-Z ]+/g)?.slice(-4));
  }
  await holder.end();
  for (const { proc } of children.values()) proc.kill("SIGKILL");
  await db.end();
  process.exit(error ? 1 : 0);
}
if (!child) process.on("unhandledRejection", finish);
main().then(() => child || finish(), finish);
