/*
 * The topics of a stored map (polis-topic-map/1) as a tree, over every layer
 * the map has: one, two, three or more. No DOM.
 */
import { stripNamePrefix } from "./density.js";

/*
 * { n, x, y, layers, topics, finest }: the comments' positions as stored
 * (y up); per topic its place in `topics` (i), its layer (0 the finest), its
 * name, its comments (`points`), those its area is drawn from (`ground`), its
 * parent (`up`, or -1 for an outermost topic), its direct subtopics (`kids`)
 * and the lowest comment id it holds (`first`); and per comment the finest
 * topic it is drawn in (`finest`), or -1. A comment held back from this reader
 * has a position and no topic, and no id.
 */
export function topicTree(doc) {
  const { x, y, id, topic: rows } = doc.points;
  const n = x.length;
  const layers = rows.length;
  const topics = doc.topics.map((t, i) => ({
    i,
    id: String(t.id),
    layer: t.level,
    name: stripNamePrefix(t.name),
    points: [],
    ground: [],
    up: -1,
    kids: [],
    first: Infinity,
  }));
  const finest = new Int32Array(n).fill(-1);
  for (let layer = layers - 1; layer >= 0; layer--) {
    for (let k = 0; k < n; k++) {
      const t = topics[rows[layer][k]];
      if (!t) continue;
      // Such a topic could become its own parent.
      if (t.layer !== layer) throw new Error("a topic's level is not its row's");
      t.points.push(k);
      finest[k] = t.i;
      if (Number.isInteger(id[k]) && id[k] < t.first) t.first = id[k];
    }
  }
  // A topic's parent is the nearest coarser layer's topic that holds most of
  // its comments. The document names a parent one layer up only, and a topic
  // may skip a layer.
  for (const t of topics) {
    for (let layer = t.layer + 1; layer < layers && t.up < 0; layer++) {
      const held = new Map();
      for (const k of t.points) {
        const v = rows[layer][k];
        if (v >= 0) held.set(v, (held.get(v) || 0) + 1);
      }
      for (const [v, count] of held) if (count * 2 > t.points.length) t.up = v;
    }
    if (t.up >= 0) topics[t.up].kids.push(t.i);
  }
  drawnIn(topics, finest);
  return { n, x, y, layers, topics, finest };
}

/*
 * The layers need not nest: a comment of one topic can be, a layer finer, in a
 * topic most of whose comments are elsewhere. It is drawn there, in its finest
 * topic. Only a topic that would lose most of its comments that way (it would
 * have no ground left to draw) takes them back from the finer ones.
 */
function drawnIn(topics, finest) {
  const back = topics.map(() => new Set());
  for (const t of topics) {
    const others = topics.filter((o) => o.layer < t.layer && !isUnder(topics, o, t.i));
    const mine = new Set(t.points);
    const lost = new Set(others.flatMap((o) => o.points.filter((k) => mine.has(k))));
    if (lost.size * 2 <= t.points.length) continue;
    for (const o of others) for (const k of o.points) if (lost.has(k)) back[o.i].add(k);
    for (const k of lost) if (topics[finest[k]].layer < t.layer) finest[k] = t.i;
  }
  for (const t of topics) {
    const left = t.points.filter((k) => !back[t.i].has(k));
    t.ground = left.length ? left : t.points;
  }
}

/* Where a layer stands between the finest (0) and the coarsest (2) of a map of
   three layers, which is what every size and colour here is given for. */
export function roleOf(layer, layers) {
  return layers > 1 ? (2 * layer) / (layers - 1) : 0;
}

/* A value given for the finest, the middle and the coarsest layer, at a role. */
export function byRole(role, [finest, middle, coarsest]) {
  return role <= 1 ? finest + (middle - finest) * role : middle + (coarsest - middle) * (role - 1);
}

/* Whether t is inside the topic numbered a, at any depth. */
export function isUnder(topics, t, a) {
  for (let up = t.up; up >= 0; up = topics[up].up) if (up === a) return true;
  return false;
}

/* The topic and every topic it is inside, outermost first. */
export function pathTo(topics, t) {
  const path = [t];
  while (path[0].up >= 0) path.unshift(topics[path[0].up]);
  return path;
}
