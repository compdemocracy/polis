// Records the biodiversity case of the topic report from public data already in
// this repository. Node 22.18 or newer (it reads a TypeScript file), no
// dependencies:
//   node queue-rs/polis-contracts/tests/fixtures/topic-report/record.cjs
//
// biodiversity.inputs.json: what a numbers job would read for this conversation:
// the topics of its topic map, the comments of its export and how many of all
// were moderated out, everyone's latest votes from votes.csv (read through the
// server's vote convention module), and the groups and their votes from the
// recorded math result. Nobody could say important when it ran, so "important"
// is 0 everywhere.
//
// biodiversity.product.json: for each comment, what the report's own code
// (client-report/src/util/normalizeConsensus.js) works out from the same groups.
"use strict";
const fs = require("fs");
const path = require("path");
const { exportToSemantic } = require("../../../../../server/src/votes/convention.ts");
const root = path.join(__dirname, "../../../../..");
const read = (f) => fs.readFileSync(path.join(root, f), "utf8");
const data = "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/";
const csv = (text) => {
  const rows = [];
  let row = [], cell = "", quoted = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (quoted) {
      if (ch !== '"') cell += ch;
      else if (text[i + 1] === '"') { cell += '"'; i++; }
      else quoted = false;
    } else if (ch === '"') quoted = true;
    else if (ch === ",") { row.push(cell); cell = ""; }
    else if (ch === "\n") { row.push(cell.replace(/\r$/, "")); rows.push(row); row = []; cell = ""; }
    else cell += ch;
  }
  if (cell || row.length) rows.push([...row, cell]);
  const head = rows.shift().map((h) => h.trim());
  return rows.map((r) => Object.fromEntries(head.map((h, i) => [h, r[i]])));
};
const map = JSON.parse(read("client-topic-map/test/fixtures/biodiversity.topic-map.json"));
const math = JSON.parse(read(data + "r4tykwac8thvzv35jrn53_math_blob.json"));
const named = (suffix) => csv(read(data + "2025-11-11-1704-r4tykwac8thvzv35jrn53-" + suffix));
const comments = new Map(named("comments.csv").map((c) => [Number(c["comment-id"]), c]));
// The export's "moderated": 1 is accepted, -1 moderated out, 0 not looked at.
const moderatedOut = [...comments.values()].filter((c) => c.moderated === "-1").length;
const waiting = [...comments.values()].filter((c) => c.moderated === "0").length;

const latest = new Map();
let first = Infinity, last = 0;
const voters = new Set();
for (const v of named("votes.csv")) {
  const at = Number(v.timestamp) * 1000, key = v["comment-id"] + " " + v["voter-id"], had = latest.get(key);
  first = Math.min(first, at);
  last = Math.max(last, at);
  voters.add(v["voter-id"]);
  if (!had || at >= had.at) latest.set(key, { at, id: Number(v["comment-id"]), vote: exportToSemantic(Number(v.vote)) });
}
const zero = () => ({ agree: 0, disagree: 0, pass: 0 });
const all = new Map();
for (const { id, vote } of latest.values()) {
  if (!all.has(id)) all.set(id, zero());
  all.get(id)[vote]++;
}
const groupVotes = math["group-votes"];
const groups = Object.keys(groupVotes).map(Number).sort((a, b) => a - b);
const ids = map.points.id.slice().sort((a, b) => a - b);
const inputs = {
  run: { job_id: map.run.jobId, created_at: map.run.createdAt, selection: null, topic_model: map.run.topicModel },
  read_at_ms: last,
  // The recorded math result says neither its environment nor its tick.
  math: null,
  conversation: {
    title: map.title,
    participants: voters.size,
    comments: { submitted: comments.size, moderated_out: moderatedOut, waiting },
    first_vote_ms: first,
    last_vote_ms: last,
  },
  groups: groups.map((id) => ({
    id,
    members: groupVotes[id]["n-members"],
    representative: math.repness[id]
      .filter((r) => ids.includes(r.tid))
      .map((r) => ({ comment: r.tid, by: r["repful-for"] })),
  })),
  comments: ids.map((id) => ({
    id,
    text: comments.get(id)["comment-body"],
    votes: all.get(id) || zero(),
    important: 0,
    // S is everyone in the group who voted, passes included.
    groups: groups.map((g) => {
      const v = groupVotes[g].votes[id] || { A: 0, D: 0, S: 0 };
      return { agree: v.A, disagree: v.D, pass: v.S - v.A - v.D };
    }),
  })),
  topics: map.topics.map((t, k) => ({
    level: t.level,
    cluster: t.cluster,
    name: t.name,
    comments: map.points.id.filter((_, i) => map.points.topic[t.level][i] === k).sort((a, b) => a - b),
  })),
};
const source = read("client-report/src/util/normalizeConsensus.js").replace(/^export /gm, "");
const { normalizeGroupConsensus } = new Function(source + "; return { normalizeGroupConsensus };")();
const product = Object.fromEntries(ids.map((id) => [id, normalizeGroupConsensus(groupVotes, id)]));
const write = (name, value) => fs.writeFileSync(path.join(__dirname, name), JSON.stringify(value, null, 1) + "\n");
write("biodiversity.inputs.json", { inputs });
write("biodiversity.product.json", { consensus: product });
console.log(ids.length + " comments, " + inputs.topics.length + " topics, " + groups.length + " groups");
