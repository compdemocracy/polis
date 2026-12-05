// The colour map's rules, on documents of one to four layers: every topic has
// its area, every comment its point, names never overlap, and a colour goes
// with what a topic holds.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { drawing, positions } from "../src/color/draw.js";
import { pieces } from "../src/color/names.js";
import { familyHues, GROUND, keepOffYellow, NO_TOPIC, topicColors } from "../src/color/palette.js";
import { pathTo, topicTree } from "../src/color/topics.js";

const here = dirname(fileURLToPath(import.meta.url));
const stored = JSON.parse(readFileSync(join(here, "..", "..", "client-topic-map", "test", "fixtures", "biodiversity.topic-map.json"), "utf8"));
const copy = (value) => JSON.parse(JSON.stringify(value));
const measure = (text) => [...text].length * 52;

function draw(doc, W = 1440, H = 900) {
  const tree = topicTree(doc);
  const steps = drawing(tree, W, H, measure);
  let parts = 0;
  for (;;) {
    const step = steps.next();
    if (step.done) return { tree, parts, ...step.value };
    if (step.value) {
      parts += 1;
      assert.equal(typeof step.value.ground, "string", "the areas and comments come before the names");
    }
  }
}

const areas = (ground) => [...ground.matchAll(/<path data-topic="(\d+)" d="(M[^"]+)"/g)].map((m) => Number(m[1]));
const circles = (ground) => [...ground.matchAll(/<circle [^>]*fill="([^"]+)"/g)].map((m) => m[1]);

/* Eight clumps of twelve comments, in pairs of pairs: a finest layer of eight
   topics, then four, two and one, as many layers as asked for. */
function nested(layers) {
  const points = { id: [], x: [], y: [], topic: Array.from({ length: layers }, () => []), text: [] };
  const topics = [];
  const first = [];
  for (let layer = 0; layer < layers; layer++) {
    first[layer] = topics.length;
    for (let cluster = 0; cluster < 8 >> layer; cluster++) topics.push({ id: `${layer}_${cluster}`, level: layer, name: `${layer}_${cluster}: Layer ${layer} topic ${cluster}` });
  }
  for (let c = 0; c < 8; c++) {
    for (let k = 0; k < 12; k++) {
      points.id.push(points.id.length);
      points.x.push((c % 4) * 4 + (c % 2) * 0.5 + Math.cos(k * 2.4) * Math.sqrt(k) * 0.3);
      points.y.push(Math.floor(c / 4) * 5 + Math.sin(k * 2.4) * Math.sqrt(k) * 0.3);
      for (let layer = 0; layer < layers; layer++) points.topic[layer].push(first[layer] + (c >> layer));
    }
  }
  return { schema: "polis-topic-map/1", topics, points };
}

function assertDrawn(doc, W, H, what) {
  const { tree, ground, names, placed, parts } = draw(doc, W, H);
  assert.equal(parts, 1, what);
  assert.doesNotMatch(ground + names, /NaN|Infinity|undefined/, what);
  assert.deepEqual(areas(ground).sort((a, b) => a - b), tree.topics.map((t) => t.i), `${what}: every topic has an area`);
  assert.equal(circles(ground).length, doc.points.x.length, `${what}: every comment is a point`);
  for (const [, d] of ground.matchAll(/ d="([^"]+)"/g)) {
    for (const [, x, y] of d.matchAll(/(-?[\d.]+) (-?[\d.]+)/g)) {
      assert.ok(x >= -1 && y >= -1 && x <= W + 1 && y <= H + 1, `${what}: every area is inside the window (${x} ${y})`);
    }
  }
  const boxes = placed.map((p) => {
    assert.ok(p.size >= 13, `${what}: no name under 13 px`);
    const w = (Math.max(...p.lines.map((l) => measure(l))) * p.size) / 100;
    const h = p.lines.length * p.lineHeight;
    return [p.x - w / 2, p.y - h / 2, p.x + w / 2, p.y + h / 2];
  });
  boxes.forEach((a, i) => {
    assert.ok(a[0] >= 0 && a[1] >= 0 && a[2] <= W && a[3] <= H, `${what}: a name inside the window`);
    for (const b of boxes.slice(i + 1)) {
      assert.ok(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1], `${what}: names do not overlap`);
    }
  });
  return { tree, placed };
}

for (const [W, H] of [[1440, 900], [390, 844]]) {
  test(`a stored map draws at ${W} by ${H}`, () => {
    const { placed } = assertDrawn(stored, W, H, "stored");
    assert.ok(placed.length > 0);
  });
  test(`maps of one, two, three and four layers draw at ${W} by ${H}`, () => {
    for (const layers of [1, 2, 3, 4]) assertDrawn(nested(layers), W, H, `${layers} layers`);
  });
}

test("a map with no topic, one comment or none draws what there is", () => {
  const none = nested(1);
  none.topics = [];
  none.points.topic = [none.points.topic[0].map(() => -1)];
  assert.deepEqual(new Set(circles(draw(none).ground)), new Set([NO_TOPIC]));
  const same = nested(1);
  same.points.x.fill(3);
  same.points.y.fill(3);
  assert.doesNotMatch(draw(same).ground, /NaN|Infinity/, "every comment at one place");
  const empty = { topics: [], points: { id: [], x: [], y: [], topic: [], text: [] } };
  assert.equal(draw(empty).ground, "");
});

test("a topic squeezed to a sliver between two others keeps its area", () => {
  const doc = nested(1);
  for (const x of [7, 7.09, 7.18]) {
    const t = doc.topics.push({ id: `0_${doc.topics.length}`, level: 0, name: `At ${x}` }) - 1;
    doc.points.id.push(doc.points.id.length);
    doc.points.x.push(x);
    doc.points.y.push(2.5);
    doc.points.topic[0].push(t);
  }
  for (const [W, H] of [[1440, 900], [390, 844]]) assertDrawn(doc, W, H, `a sliver at ${W}`);
});

test("a comment held back from this reader is a bare grey point", () => {
  // The form the route sends: positions last, no id, no topic at any layer.
  const doc = copy(stored);
  const n = doc.points.x.length;
  for (let k = n - 20; k < n; k++) {
    doc.points.id[k] = null;
    for (const row of doc.points.topic) row[k] = -1;
  }
  doc.points.moderatedOut = 20;
  const { ground, tree } = draw(doc);
  const fills = circles(ground);
  assert.equal(fills.length, n);
  for (const fill of fills.slice(n - 20)) assert.equal(fill, NO_TOPIC);
  for (const t of tree.topics) assert.ok(t.points.every((k) => k < n - 20));
});

test("every comment is inside the window", () => {
  for (const [W, H] of [[1440, 900], [390, 844], [320, 320]]) {
    const { px, py } = positions(topicTree(stored), W, H);
    assert.ok(px.every((x) => x >= 0 && x <= W) && py.every((y) => y >= 0 && y <= H));
  }
});

/* ---------------------------------------------------------------- the tree */

test("a topic's parent is the nearest coarser topic that holds most of its comments, also past a layer", () => {
  const doc = nested(3);
  const middle = doc.topics.findIndex((t) => t.id === "1_0");
  // Take the middle topic away from its first subtopic's comments.
  doc.points.topic[1] = doc.points.topic[1].map((t, k) => (k < 12 && t === middle ? -1 : t));
  const { topics } = topicTree(doc);
  const id = (i) => (i < 0 ? null : topics[i].id);
  assert.equal(id(topics.find((t) => t.id === "0_0").up), "2_0");
  assert.equal(id(topics.find((t) => t.id === "0_1").up), "1_0");
  assert.deepEqual(pathTo(topics, topics.find((t) => t.id === "0_1")).map((t) => t.id), ["2_0", "1_0", "0_1"]);
  assert.equal(topics.find((t) => t.id === "0_1").name, "Layer 0 topic 1", "its name without its number");
});

test("a map where a topic's level is not its row's is refused", () => {
  const doc = nested(3);
  doc.topics.find((t) => t.id === "1_0").level = 0;
  assert.throws(() => topicTree(doc), /level/);
});

test("a coarse topic whose comments are all in finer topics that belong elsewhere keeps its own ground", () => {
  // The twelve comments of one clump are in the finest topics 0 and 1, whose
  // other comments are in other clumps, and a layer up are a topic of their own.
  const doc = nested(2);
  const own = doc.topics.push({ id: "1_9", level: 1, name: "1_9: Its own" }) - 1;
  for (let k = 48; k < 60; k++) {
    doc.points.topic[0][k] = k % 2;
    doc.points.topic[1][k] = own;
  }
  const { ground, tree } = draw(doc);
  assert.ok(areas(ground).includes(own));
  assert.equal(tree.topics[own].kids.length, 0);
  assert.equal(tree.finest[48], own, "those comments are drawn in it");
  assert.ok(!tree.topics[0].ground.includes(48));
  assert.deepEqual(tree.topics[0].ground, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
  // Where the layers nest, every topic's ground is its comments.
  for (const t of topicTree(nested(3)).topics) assert.deepEqual(t.ground, t.points);
});

/* -------------------------------------------------------------- the colours */

const hueOf = (color) => Number(/([\d.]+)\)$/.exec(color)[1]);

test("outermost topics take different hues, none of them yellow or tan, and the first are the same for any number", () => {
  assert.deepEqual(familyHues(5), [162, 350, 248, 22, 302]);
  for (const n of [0, 1, 2, 5, 13, 40, 100]) {
    const hues = familyHues(n);
    assert.equal(hues.length, n);
    assert.equal(new Set(hues).size, n);
    assert.deepEqual(hues, familyHues(100).slice(0, n));
    for (const h of hues) assert.ok(h <= 45 || h >= 140, String(h));
  }
  assert.equal(keepOffYellow(60), 45);
  assert.equal(keepOffYellow(120), 140);
  assert.equal(keepOffYellow(-10), 350);
  assert.equal(GROUND, "#ffffff");
});

test("no colour of a map of many topics is yellow or tan, and each outermost topic has its own", () => {
  const doc = { topics: [], points: { id: [], x: [], y: [], topic: [[], []], text: [] } };
  for (let i = 0; i < 40; i++) {
    doc.topics.push({ id: `1_${i}`, level: 1, name: `Family ${i}` });
    for (let j = 0; j < 4; j++) {
      const t = doc.topics.push({ id: `0_${i * 4 + j}`, level: 0, name: `Topic ${i}.${j}` }) - 1;
      for (let k = 0; k < 3; k++) {
        doc.points.id.push(doc.points.id.length);
        doc.points.x.push((i % 8) * 10 + j * 2 + k * 0.1);
        doc.points.y.push(Math.floor(i / 8) * 10);
        doc.points.topic[0].push(t);
        doc.points.topic[1].push(t - j - 1);
      }
    }
  }
  const tree = topicTree(doc);
  const colors = topicColors(tree);
  const outer = tree.topics.filter((t) => t.up < 0);
  assert.equal(outer.length, 40);
  assert.equal(new Set(outer.map((t) => colors[t.i].fill)).size, 40);
  for (const c of colors) for (const part of [c.fill, c.line, c.ink, c.dot]) assert.ok(hueOf(part) <= 45 || hueOf(part) >= 140, part);
});

test("the layers of three take the palette's lightness and strength, and siblings turn and alternate", () => {
  const tree = topicTree(nested(3));
  const colors = topicColors(tree);
  const fill = (id) => colors[tree.topics.findIndex((t) => t.id === id)].fill;
  assert.equal(fill("2_0"), "oklch(0.905 0.058 162.0)");
  assert.equal(fill("2_1"), "oklch(0.905 0.058 350.0)");
  assert.equal(fill("1_0"), "oklch(0.823 0.092 149.0)");
  assert.equal(fill("1_1"), "oklch(0.847 0.092 175.0)");
  assert.equal(fill("0_0"), "oklch(0.733 0.122 141.0)");
  assert.equal(fill("0_1"), "oklch(0.777 0.122 157.0)");
});

test("a colour goes with what a topic holds: not with its number, its place or the topics that come after it", () => {
  const familyOf = (doc) => {
    const tree = topicTree(doc);
    const colors = topicColors(tree);
    return Object.fromEntries(tree.topics.filter((t) => t.up < 0).map((t) => [t.name, colors[t.i].fill]));
  };
  const doc = nested(1);
  const before = familyOf(doc);

  // The next run numbers its topics in another order, and lays them out turned over.
  const again = copy(doc);
  again.topics.reverse();
  again.points.topic = [again.points.topic[0].map((t) => 7 - t)];
  again.points.x = again.points.x.map((x) => -x);
  assert.deepEqual(familyOf(again), before);

  // New comments arrive: some join an old topic, others make a new one.
  const grown = copy(again);
  const added = grown.topics.push({ id: "0_8", level: 0, name: "0_8: New" }) - 1;
  for (let k = 0; k < 20; k++) {
    grown.points.id.push(1000 + k);
    grown.points.x.push(30 + k * 0.1);
    grown.points.y.push(1);
    grown.points.topic[0].push(k < 5 ? 0 : added);
  }
  const { New, ...old } = familyOf(grown);
  assert.deepEqual(old, before);
  assert.ok(New && !Object.values(before).includes(New));
});

/* --------------------------------------------------------------- the names */

test("a name breaks at spaces, after a hyphen inside a word, and between words where the script writes no spaces", () => {
  const texts = (name) => pieces(name).map((p) => (p.space ? "_" : "") + p.text);
  assert.deepEqual(texts("Housing and rent"), ["Housing", "_and", "_rent"]);
  assert.deepEqual(texts("Wasser- und Online-Rücksendungen"), ["Wasser-", "_und", "_Online-", "Rücksendungen"]);
  assert.deepEqual(texts("BG 2050-51"), ["BG", "_2050-51"]);
  const han = pieces("私密影像的定義範圍");
  assert.ok(han.length > 1);
  assert.equal(han.map((p) => p.text).join(""), "私密影像的定義範圍");
  assert.ok(han.every((p) => !p.space));
  assert.deepEqual(pieces("  "), []);
});

test("a name is written as text, whatever it holds", () => {
  const doc = nested(1);
  doc.topics[0].name = '0_0: <img src=x onerror="alert(1)"> & more';
  const { names } = draw(doc);
  assert.ok(!names.includes("<img"));
  assert.ok(names.includes("&lt;img"));
  assert.ok(names.includes("&amp;"));
});
