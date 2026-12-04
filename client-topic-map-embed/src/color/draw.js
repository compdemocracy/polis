/*
 * The map of a stored document, filling a window of W by H px, as SVG. The two
 * axes are scaled separately, so the map fills the window's shape. No DOM.
 */
import { outline, topicAreas, unitOf } from "./areas.js";
import { placeNames } from "./names.js";
import { NO_TOPIC, topicColors } from "./palette.js";
import { byRole, roleOf } from "./topics.js";

const LINE_WIDTH = [0.8, 1.2, 1.8];
const num = (v, digits = 1) => v.toFixed(digits);
const escape = (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/* One axis: every comment inside the window, and every comment of a topic far
   enough in for its topic's area. */
function fit(values, inTopic, size, R) {
  const edge = 8;
  let low = Infinity;
  let high = -Infinity;
  let topicLow = Infinity;
  let topicHigh = -Infinity;
  values.forEach((v, k) => {
    low = Math.min(low, v);
    high = Math.max(high, v);
    if (!inTopic(k)) return;
    topicLow = Math.min(topicLow, v);
    topicHigh = Math.max(topicHigh, v);
  });
  if (topicLow > topicHigh) {
    topicLow = low;
    topicHigh = high;
  }
  // Each is a limit only where there is a distance to scale.
  const scale = Math.min(
    ...[
      [size - 2 * R, topicHigh - topicLow],
      [size - R - edge, high - topicLow],
      [size - R - edge, topicHigh - low],
      [size - 2 * edge, high - low],
    ].map(([room, distance]) => (distance > 0 ? room / distance : Infinity)),
  );
  if (!Number.isFinite(scale)) return () => size / 2;
  const from = Math.max(R - topicLow * scale, edge - low * scale);
  const to = Math.min(size - R - topicHigh * scale, size - edge - high * scale);
  return (v) => v * scale + (from + to) / 2;
}

/* The comments' positions in the window; the document's y points up. `more` px
   are left at the edges beyond the room an area usually takes. */
export function positions({ n, x, y, finest }, W, H, more = 0) {
  if (!n) return { px: [], py: [] };
  const R = 0.088 * Math.min(W, H) + more;
  const inTopic = (k) => finest[k] >= 0;
  const down = y.map((v) => -v);
  return { px: x.map(fit(x, inTopic, W, R)), py: down.map(fit(down, inTopic, H, R)) };
}

/* How far the areas reach past the window, in px; 0 when they do not. */
function past({ grid: { cell, off }, areas }, W, H) {
  let most = 0;
  for (const a of areas) {
    for (let y = 0; y < a.gh; y++) {
      for (let x = 0; x < a.gw; x++) {
        if (a.g[y * a.gw + x] <= 0) continue;
        const px = (x + a.x0) * cell - off;
        const py = (y + a.y0) * cell - off;
        // An outline runs up to one cell beyond the last cell inside it.
        most = Math.max(most, cell - px, cell - py, px + cell - W, py + cell - H);
      }
    }
  }
  return most;
}

/*
 * Generator of the drawing. It yields null while it works, and once
 * { ground }: the areas and the comments, which a page can show while the
 * names are still being placed. It returns { ground, names, placed }, the two
 * parts as SVG and the placed names.
 */
export function* drawing(tree, W, H, measure) {
  const { topics, layers, n, finest } = tree;
  const u = unitOf(W, H);
  const colors = topicColors(tree);
  let { px, py } = positions(tree, W, H);
  let shaped = yield* topicAreas(tree, W, H, px, py);
  // The areas of a small conversation can reach past the window: drawn again
  // with that much more room.
  let more = 0;
  for (let i = 0; i < 4; i++) {
    const over = past(shaped, W, H);
    if (!over) break;
    more += over + 2;
    ({ px, py } = positions(tree, W, H, more));
    shaped = yield* topicAreas(tree, W, H, px, py);
  }

  const ground = [];
  for (let layer = layers - 1; layer >= 0; layer--) {
    const width = num(byRole(roleOf(layer, layers), LINE_WIDTH) * u, 2);
    for (const t of topics) {
      if (t.layer !== layer) continue;
      const d = outline(shaped.areas[t.i], shaped.grid)
        .map((ring) => "M" + ring.map(([x, y]) => num(x) + " " + num(y)).join("L") + "Z")
        .join("");
      const c = colors[t.i];
      if (d) ground.push(`<path data-topic="${t.i}" d="${d}" fill-rule="evenodd" fill="${c.fill}" stroke="${c.line}" stroke-width="${width}"/>`);
    }
    yield null;
  }
  const r = num(1.9 * u, 2);
  for (let k = 0; k < n; k++) {
    const t = finest[k];
    const [fill, opacity] = t < 0 ? [NO_TOPIC, 0.8] : [colors[t].dot, 0.75];
    ground.push(`<circle cx="${num(px[k])}" cy="${num(py[k])}" r="${r}" fill="${fill}" fill-opacity="${opacity}"/>`);
  }
  yield { ground: ground.join("") };

  const placed = yield* placeNames(tree, W, H, px, py, shaped, measure);
  // Finer names are written last, over the coarser areas' names.
  const names = placed
    .slice()
    .sort((a, b) => topics[b.topic].layer - topics[a.topic].layer)
    .map((p) => {
      const c = colors[p.topic];
      const finestLayer = topics[p.topic].layer === 0;
      const first = p.y - (p.lines.length * p.lineHeight) / 2 + p.lineHeight / 2 + p.size * 0.355;
      const lines = p.lines.map((l, i) => `<tspan x="${num(p.x)}" y="${num(first + i * p.lineHeight)}">${escape(l)}</tspan>`).join("");
      return (
        `<text data-name="${p.topic}" font-size="${num(p.size, 2)}" font-weight="${p.weight}" fill="${c.ink}" stroke="${c.fill}"` +
        ` stroke-opacity="${finestLayer ? 0.8 : 0.6}" stroke-width="${num(finestLayer ? 3 * u : p.size * 0.11)}">${lines}</text>`
      );
    })
    .join("");
  return { ground: ground.join(""), names, placed };
}
