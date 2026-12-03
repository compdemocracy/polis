/*
 * Where the topics' names go, for a window of W by H px. No DOM: the page hands
 * in `measure(text, weight)`, the width in px of a text at 100 px.
 *
 * Every name is tried on one to five lines at every place in its own area; each
 * in turn takes its best place given the others, overlap costing more each
 * round; of the sizes tried, the one that places most names is kept, the
 * largest first. No name is set under MIN_PX, none overlaps another, and one
 * with no room is left out.
 */
import { unitOf } from "./areas.js";
import { byRole, pathTo, roleOf } from "./topics.js";

export const MIN_PX = 13;
/* Per layer, finest to coarsest: the weight, the type of the smallest and the
   largest topic, the air around a name, and how much of a name may lie outside
   its own area. Sizes are in the drawing's unit (unitOf). */
const WEIGHT = [450, 600, 700];
const SMALL = [14, 19, 31];
const LARGE = [16.5, 23, 40];
const AIR = [2.5, 3.5, 5];
const OUTSIDE = [0.36, 0.2, 0.13];
const LINE_HEIGHT = [1.1, 1.1, 1.06];
const STEP = [4, 6, 8];
const KIDS_COST = [0, 46, 130];
const FOREIGN_MAX = 0.03;
const MAX_LINES = 5;
const ROUNDS = 46;
const SIZE_FROM = 1.3;
const SIZE_TO = 0.6;
const SIZE_STEP = 0.06;

/* ------------------------------------------------------------------- text */

/* The pieces a name may be broken into: at its spaces, after a hyphen inside a
   word, and between words where the script writes none (Chinese, Japanese).
   `space` is whether the piece follows a space. */
export function pieces(name) {
  const out = [];
  for (const word of name.split(/\s+/).filter(Boolean)) {
    word
      .replace(/(\p{L}-)(?=\p{L})/gu, "$1\n") // a word holds no line break of its own
      .split("\n")
      .flatMap((part) => (/[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u.test(part) ? unspaced(part) : [part]))
      .forEach((text, i) => out.push({ text, space: i === 0 && out.length > 0 }));
  }
  return out;
}

function unspaced(text) {
  if (typeof Intl === "undefined" || !Intl.Segmenter) return [...text];
  const out = [];
  for (const { segment, isWordLike } of new Intl.Segmenter(undefined, { granularity: "word" }).segment(text)) {
    // Punctuation stays with the word before it.
    if (isWordLike || out.length === 0) out.push(segment);
    else out[out.length - 1] += segment;
  }
  return out;
}

/* The name on exactly n lines, as even as its pieces allow, or null. */
function wrapEven(parts, widths, space, n) {
  const fill = (max) => {
    const lines = [];
    let text = "";
    let w = 0;
    parts.forEach((p, i) => {
      const wider = text ? w + (p.space ? space : 0) + widths[i] : widths[i];
      if (text && wider > max) {
        lines.push({ text, w });
        text = p.text;
        w = widths[i];
      } else {
        text += (text && p.space ? " " : "") + p.text;
        w = wider;
      }
    });
    lines.push({ text, w });
    return lines;
  };
  let low = Math.max(...widths);
  let high = widths.reduce((a, b) => a + b + space, 0);
  let best = fill(high + 0.01);
  for (let i = 0; i < 18; i++) {
    const middle = (low + high) / 2;
    const lines = fill(middle + 0.01);
    if (lines.length <= n) {
      best = lines;
      high = middle;
    } else low = middle;
  }
  return best.length === n ? { lines: best.map((l) => l.text), w: Math.max(...best.map((l) => l.w)) } : null;
}

/* A name's shapes, at 100 px: one per number of lines it can be set on. */
function shapes(name, weight, measure) {
  const parts = pieces(name);
  if (!parts.length) return [];
  const widths = parts.map((p) => measure(p.text, weight));
  const space = measure(" ", weight);
  const out = [];
  for (let n = 1; n <= Math.min(MAX_LINES, parts.length); n++) {
    const shape = wrapEven(parts, widths, space, n);
    if (shape) out.push(shape);
  }
  return out;
}

/* ------------------------------------------------------- counting in a box */

/* A summed table of `value(x, y)` over a window of the grid: how much of it
   lies in any box, in four reads. Outside the window everything is 0. */
function table({ x0, y0, gw, gh }, value) {
  const w = gw + 1;
  const s = new Float64Array(w * (gh + 1));
  for (let y = 0; y < gh; y++) {
    let row = 0;
    for (let x = 0; x < gw; x++) {
      row += value(x + x0, y + y0);
      s[(y + 1) * w + x + 1] = s[y * w + x + 1] + row;
    }
  }
  return (bx0, by0, bx1, by1) => {
    const ax = Math.max(0, bx0 - x0);
    const ay = Math.max(0, by0 - y0);
    const cx = Math.min(gw, bx1 - x0);
    const cy = Math.min(gh, by1 - y0);
    if (cx <= ax || cy <= ay) return 0;
    return s[cy * w + cx] - s[ay * w + cx] - s[cy * w + ax] + s[ay * w + ax];
  };
}

/* An area as a window of the grid: whether a cell is inside it. */
const holds = (a) => (x, y) => {
  const ax = x - a.x0;
  const ay = y - a.y0;
  return ax >= 0 && ay >= 0 && ax < a.gw && ay < a.gh && a.g[ay * a.gw + ax] > 0 ? 1 : 0;
};

/* ------------------------------------------------------------------- places */

/* Overlap of two boxes, 0 when they do not touch. */
function overlap(a, b) {
  const w = Math.min(a.x1, b.x1) - Math.max(a.x0, b.x0);
  if (w <= 0) return 0;
  const h = Math.min(a.y1, b.y1) - Math.max(a.y0, b.y0);
  return h > 0 ? (w * h) / 400 + 1 : 0;
}

/*
 * Generator of the placed names: { topic (its number), x, y, size, lines,
 * lineHeight, weight }, with (x, y) the middle of the name. It yields while it
 * works, so that a page can stay responsive.
 */
export function* placeNames({ topics, layers, n }, W, H, px, py, { grid, areas }, measure) {
  const { gw, gh, cell, off } = grid;
  const u = unitOf(W, H);
  const largest = [];
  for (const t of topics) largest[t.layer] = Math.max(largest[t.layer] || 0, t.points.length);

  // How many areas hold each cell; less a topic's own, those it is inside and
  // those inside it, that is how many foreign areas do.
  const cover = new Uint16Array(gw * gh);
  for (const a of areas) {
    for (let y = 0; y < a.gh; y++) for (let x = 0; x < a.gw; x++) if (a.g[y * a.gw + x] > 0) cover[(y + a.y0) * gw + x + a.x0] += 1;
  }
  const dots = new Uint16Array(gw * gh);
  for (let k = 0; k < n; k++) {
    const x = Math.floor((px[k] + off) / cell);
    const y = Math.floor((py[k] + off) / cell);
    if (x >= 0 && y >= 0 && x < gw && y < gh) dots[y * gw + x] += 1;
  }
  const dotsIn = table({ x0: 0, y0: 0, gw, gh }, (x, y) => dots[y * gw + x]);

  const below = (t) => t.kids.flatMap((c) => [topics[c], ...below(topics[c])]);
  const items = [];
  for (const t of topics) {
    const at = (values) => byRole(roleOf(t.layer, layers), values);
    // The topics of a map of one layer are set as large as a coarsest layer's.
    const type = (values) => (layers > 1 ? at(values) : values[2]);
    const a = areas[t.i];
    const inside = holds(a);
    let x0 = Infinity;
    let y0 = Infinity;
    let x1 = -Infinity;
    let y1 = -Infinity;
    for (let y = 0; y < a.gh; y++) {
      for (let x = 0; x < a.gw; x++) {
        if (a.g[y * a.gw + x] <= 0) continue;
        x0 = Math.min(x0, x + a.x0);
        x1 = Math.max(x1, x + a.x0);
        y0 = Math.min(y0, y + a.y0);
        y1 = Math.max(y1, y + a.y0);
      }
    }
    if (x0 > x1) continue; // no ground of its own: no name
    const weight = Math.round(type(WEIGHT));
    const item = {
      t,
      weight,
      air: at(AIR) * u,
      size: (type(SMALL) + (type(LARGE) - type(SMALL)) * Math.sqrt(t.points.length / largest[t.layer])) * u,
      lineHeight: type(LINE_HEIGHT),
      outsideMax: at(OUTSIDE),
      step: Math.round(at(STEP)),
      kidsCost: at(KIDS_COST),
      shapes: shapes(t.name, weight, measure),
      box: { x0: x0 * cell - off, y0: y0 * cell - off, x1: x1 * cell - off, y1: y1 * cell - off },
      cx: t.ground.reduce((s, k) => s + px[k], 0) / t.ground.length,
      cy: t.ground.reduce((s, k) => s + py[k], 0) / t.ground.length,
      insideIn: table(a, inside),
      places: [],
    };
    if (!item.shapes.length) continue;
    // The ground a name set at the largest size could reach from its area.
    const most = Math.max(MIN_PX, item.size * SIZE_FROM);
    const reachX = Math.ceil(((Math.max(...item.shapes.map((s) => s.w)) * most) / 200 + item.air) / cell) + 1;
    const reachY = Math.ceil((item.shapes.length * most * item.lineHeight) / 2 / cell + item.air / cell) + 1;
    const ground = { x0: Math.max(0, x0 - reachX), y0: Math.max(0, y0 - reachY) };
    ground.gw = Math.min(gw, x1 + reachX + 1) - ground.x0;
    ground.gh = Math.min(gh, y1 + reachY + 1) - ground.y0;
    const related = [...pathTo(topics, t), ...below(t)].map((o) => holds(areas[o.i]));
    item.foreignIn = table(ground, (x, y) => {
      let c = cover[y * gw + x];
      for (let i = 0; i < related.length && c > 0; i++) c -= related[i](x, y);
      return c > 0 ? 1 : 0;
    });
    const kids = t.kids.map((c) => holds(areas[c]));
    item.kidsIn = kids.length ? table(a, (x, y) => (kids.some((k) => k(x, y)) ? 1 : 0)) : null;
    items.push(item);
    yield;
  }
  // Coarse names first, then the larger topics.
  items.sort((a, b) => b.t.layer - a.t.layer || b.t.points.length - a.t.points.length || a.t.i - b.t.i);

  /* Every place a name may take at a size, the best first. */
  function places(item, size) {
    const { t, box, air, cx, cy } = item;
    const reach = Math.max(60, (box.x1 - box.x0 + box.y1 - box.y0) / 4);
    const out = [];
    for (const shape of item.shapes) {
      const w = (shape.w * size) / 100 / 2 + air;
      const h = (shape.lines.length * size * item.lineHeight) / 2 + air;
      for (let y = box.y0; y <= box.y1; y += item.step) {
        if (y - h < 4 || y + h > H - 4) continue;
        for (let x = box.x0; x <= box.x1; x += item.step) {
          if (x - w < 4 || x + w > W - 4) continue;
          const bx0 = Math.max(0, Math.round((x - w + off) / cell));
          const by0 = Math.max(0, Math.round((y - h + off) / cell));
          const bx1 = Math.min(gw, Math.round((x + w + off) / cell));
          const by1 = Math.min(gh, Math.round((y + h + off) / cell));
          const cells = (bx1 - bx0) * (by1 - by0);
          if (cells <= 0) continue;
          const outside = 1 - item.insideIn(bx0, by0, bx1, by1) / cells;
          if (outside > item.outsideMax) continue;
          const foreign = item.foreignIn(bx0, by0, bx1, by1) / cells;
          if (foreign > FOREIGN_MAX) continue;
          let cost = outside * 620 + foreign * 1200 + (Math.hypot(x - cx, y - cy) / reach) * 14;
          if (item.kidsIn) cost += (item.kidsIn(bx0, by0, bx1, by1) / cells) * item.kidsCost;
          cost += Math.min(20, (dotsIn(bx0, by0, bx1, by1) / cells) * 220) + shape.lines.length * 2;
          out.push({ x0: x - w, y0: y - h, x1: x + w, y1: y + h, x, y, cost, shape, size, topic: t.i });
        }
      }
    }
    return out.sort((p, q) => p.cost - q.cost);
  }

  let best = null;
  for (let grow = SIZE_FROM; grow > SIZE_TO; grow -= SIZE_STEP) {
    for (const item of items) {
      const size = Math.max(MIN_PX, item.size * grow);
      if (item.placesAt === size) continue; // as small as it goes: the same places
      item.placesAt = size;
      item.places = places(item, size);
      item.reach = item.places.reduce(
        (r, p) => ({ x0: Math.min(r.x0, p.x0), y0: Math.min(r.y0, p.y0), x1: Math.max(r.x1, p.x1), y1: Math.max(r.y1, p.y1) }),
        { x0: Infinity, y0: Infinity, x1: -Infinity, y1: -Infinity },
      );
      yield;
    }
    // Only names whose places can touch are ever compared.
    const near = items.map((a) => items.map((b, j) => (b !== a && overlap(a.reach, b.reach) ? j : -1)).filter((j) => j >= 0));
    const now = items.map((item) => item.places[0] || null);
    for (let round = 0; round < ROUNDS; round++) {
      const weight = 6 * Math.pow(1.17, round);
      for (let s = 0; s < items.length; s++) {
        const i = round % 2 ? items.length - 1 - s : s;
        const { places: options } = items[i];
        if (!options.length) continue;
        const others = near[i].map((j) => now[j]).filter(Boolean);
        let pick = null;
        let least = Infinity;
        for (let o = 0; o < options.length && options[o].cost < least; o++) {
          let cost = options[o].cost;
          for (let j = 0; j < others.length && cost < least; j++) cost += weight * overlap(options[o], others[j]);
          if (cost < least) {
            least = cost;
            pick = options[o];
          }
        }
        now[i] = pick;
      }
      // What stands: each name in order that overlaps none before it.
      const kept = [];
      const stands = new Uint8Array(items.length);
      let cost = 0;
      for (let i = 0; i < items.length; i++) {
        if (!now[i] || near[i].some((j) => stands[j] && overlap(now[j], now[i]))) continue;
        stands[i] = 1;
        kept.push({ item: items[i], place: now[i] });
        cost += now[i].cost;
      }
      if (!best || kept.length > best.kept.length || (kept.length === best.kept.length && grow === best.grow && cost < best.cost)) best = { kept, cost, grow };
      yield;
    }
    if (best.kept.length === topics.length) break;
  }
  if (!best) return [];
  return best.kept.map(({ item, place }) => ({
    topic: place.topic,
    x: place.x,
    y: place.y,
    size: place.size,
    lines: place.shape.lines,
    lineHeight: place.size * item.lineHeight,
    weight: item.weight,
  }));
}
