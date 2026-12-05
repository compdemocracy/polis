/*
 * The coloured areas: one for every topic of every layer, for a window of
 * W by H px. No DOM.
 *
 * Each topic's comments, blurred into a density, become a shape (a cell is in
 * the topic of its layer that is densest there, for that topic's own peak).
 * Shapes of one layer never overlap, and a topic's shape holds its subtopics'
 * shapes with a rim around them. A shape is a grid of signed distances to its
 * outline, in px, positive inside.
 *
 * A topic's grids cover only the window around its own ground, never the whole
 * map: the work then follows the area the topics cover, not the number of
 * topics times the size of the map. Outside its window a topic is FAR away.
 */
import { blurRadius, contourSegs, densityGrid } from "./density.js";
import { byRole, isUnder, roleOf } from "./topics.js";

const FAR = -1e4;
/* The density that bounds a topic, as a part of its peak. */
const CUT = 0.05;
/* The blur, as a part of the window's shorter side. */
const SIGMA = [0.026, 0.03, 0.034];
/* The rim around a topic's subtopics, and the gap between neighbours, in px at
   the scale unit below. */
const RIM = [0, 8, 11];
const GAP = 1.6;
const SMOOTHING = 5;
const SPECK = 40;

/* The unit every px size of the drawing is given in: 1 at about 1600 x 1000. */
export const unitOf = (W, H) => Math.sqrt((W * H) / 1.6e6);

/*
 * Generator of the areas: { grid: { gw, gh, cell, off }, areas }, with areas[i]
 * = { x0, y0, gw, gh, g } in cells of the grid. It yields between topics, so
 * that a page can stay responsive.
 */
export function* topicAreas({ topics, layers }, W, H, px, py) {
  const m = Math.min(W, H);
  const u = unitOf(W, H);
  const cell = Math.max(2, Math.round(m / 300));
  // The grid reaches past the window, so that every outline closes.
  const off = 8 * cell;
  const grid = { cell, off, gw: Math.ceil((W + 2 * off) / cell) + 2, gh: Math.ceil((H + 2 * off) / cell) + 2 };
  const gap = GAP * u;
  // How far from its outline a shape is still asked about: the rims of the
  // layers around it, the gaps, and the smoothing.
  const margin = Math.ceil(((layers - 1) * RIM[2] * u + 6 * gap) / cell) + SMOOTHING + 3;

  // Densities, each in the window the blur reaches.
  const own = [];
  for (const t of topics) {
    const x = t.ground.map((k) => px[k] + off);
    const y = t.ground.map((k) => py[k] + off);
    const sigma = byRole(roleOf(t.layer, layers), SIGMA) * m;
    const box = windowOf(x, y, cell, 3 * blurRadius(sigma, cell) + 2, grid);
    const { g, peak } = densityGrid({ x, y }, box, cell, sigma);
    if (peak > 0) for (let i = 0; i < g.length; i++) g[i] /= peak;
    own.push({ ...box, g });
    yield;
  }

  const areas = new Array(topics.length);
  for (let layer = 0; layer < layers; layer++) {
    const same = topics.filter((t) => t.layer === layer);
    const best = new Int32Array(grid.gw * grid.gh).fill(-1);
    const density = new Float32Array(grid.gw * grid.gh);
    for (const t of same) {
      const a = own[t.i];
      for (let y = 0; y < a.gh; y++) {
        for (let x = 0; x < a.gw; x++) {
          const v = a.g[y * a.gw + x];
          const q = (y + a.y0) * grid.gw + x + a.x0;
          if (v > CUT && v > density[q]) {
            density[q] = v;
            best[q] = t.i;
          }
        }
      }
    }
    const rim = byRole(roleOf(layer, layers), RIM) * u;
    for (const t of same) {
      // The window of its own ground and of its subtopics' windows.
      let box = around(own[t.i], margin, grid);
      for (const c of t.kids) box = union(box, areas[c]);
      const inside = new Uint8Array(box.gw * box.gh);
      for (let y = 0; y < box.gh; y++) {
        for (let x = 0; x < box.gw; x++) inside[y * box.gw + x] = best[(y + box.y0) * grid.gw + x + box.x0] === t.i ? 1 : 0;
      }
      const a = { ...box, g: signedDistance(inside, box.gw, box.gh, cell) };
      if (layer === 0) for (let i = 0; i < a.g.length; i++) a.g[i] -= gap;
      areas[t.i] = a;
      // Hold every subtopic, with a rim around it.
      for (const c of t.kids) {
        together(a, areas[c], (p, q, b) => {
          if (b.g[q] + rim > a.g[p]) a.g[p] = b.g[q] + rim;
        });
      }
      yield;
    }
    // Keep off every finer area that is not its own.
    for (const t of same) {
      const a = areas[t.i];
      for (const o of topics) {
        if (o.layer >= layer || isUnder(topics, o, t.i)) continue;
        together(a, areas[o.i], (p, q, b) => {
          const limit = -b.g[q] - 2 * gap;
          if (limit < a.g[p]) a.g[p] = limit;
        });
      }
    }
    yield;
    // Two of a layer that still meet share the ground between them.
    for (let i = 0; i < same.length; i++) {
      for (let j = i + 1; j < same.length; j++) {
        const a = areas[same[i].i];
        together(a, areas[same[j].i], (p, q, b) => {
          if (a.g[p] + b.g[q] <= -2 * gap) return;
          const half = (a.g[p] - b.g[q]) / 2;
          a.g[p] = Math.min(a.g[p], half - gap);
          b.g[q] = Math.min(b.g[q], -half - gap);
        });
      }
    }
    yield;
  }
  // Subtopics stay inside what is left of their parent.
  for (let layer = layers - 2; layer >= 0; layer--) {
    for (const t of topics) {
      if (t.layer !== layer || t.up < 0) continue;
      const a = areas[t.i];
      together(a, areas[t.up], (p, q, b) => {
        if (b.g[q] - 3 * u < a.g[p]) a.g[p] = b.g[q] - 3 * u;
      });
    }
  }
  for (const t of topics) {
    const a = areas[t.i];
    const before = a.g.slice();
    smooth(a);
    // A sliver too thin to smooth stays as it was: no topic loses its area here.
    if (!a.g.some((v) => v > 0)) a.g = before;
  }
  return { grid, areas };
}

/* An area's outline, as closed rings of [x, y] in px of the window. */
export function outline(area, { cell, off }) {
  return rings(contourSegs(area.g, area.gw, area.gh, 0)).map((ring) =>
    ring.map(([x, y]) => [(x + area.x0) * cell - off, (y + area.y0) * cell - off]),
  );
}

/* ---------------------------------------------------------------- windows */

/* The cells the points lie in and `pad` cells around them, within the grid. */
function windowOf(x, y, cell, pad, grid) {
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (let i = 0; i < x.length; i++) {
    const gx = Math.floor(x[i] / cell);
    const gy = Math.floor(y[i] / cell);
    if (gx < x0) x0 = gx;
    if (gx > x1) x1 = gx;
    if (gy < y0) y0 = gy;
    if (gy > y1) y1 = gy;
  }
  if (x0 > x1) return { x0: 0, y0: 0, gw: 1, gh: 1 };
  return around({ x0, y0, gw: x1 - x0 + 1, gh: y1 - y0 + 1 }, pad, grid);
}

function around(box, pad, grid) {
  const x0 = Math.max(0, box.x0 - pad);
  const y0 = Math.max(0, box.y0 - pad);
  return { x0, y0, gw: Math.min(grid.gw, box.x0 + box.gw + pad) - x0, gh: Math.min(grid.gh, box.y0 + box.gh + pad) - y0 };
}

function union(a, b) {
  const x0 = Math.min(a.x0, b.x0);
  const y0 = Math.min(a.y0, b.y0);
  return { x0, y0, gw: Math.max(a.x0 + a.gw, b.x0 + b.gw) - x0, gh: Math.max(a.y0 + a.gh, b.y0 + b.gh) - y0 };
}

/* Calls each(p, q, b) for every cell both windows hold: p its place in a, q in b. */
function together(a, b, each) {
  const x0 = Math.max(a.x0, b.x0);
  const x1 = Math.min(a.x0 + a.gw, b.x0 + b.gw);
  const y1 = Math.min(a.y0 + a.gh, b.y0 + b.gh);
  for (let y = Math.max(a.y0, b.y0); y < y1; y++) {
    let p = (y - a.y0) * a.gw + x0 - a.x0;
    let q = (y - b.y0) * b.gw + x0 - b.x0;
    for (let x = x0; x < x1; x++) each(p++, q++, b);
  }
}

/* -------------------------------------------------------------- distances */

/* Exact squared distance, in cells, to the nearest cell that is `want`
   (Felzenszwalb and Huttenlocher's distance transform). */
function distances(mask, want, gw, gh) {
  const INF = 1e12;
  const f = new Float64Array(gw * gh);
  const size = Math.max(gw, gh);
  const line = new Float64Array(size);
  const d = new Float64Array(size);
  const v = new Int32Array(size);
  const z = new Float64Array(size + 1);
  for (let i = 0; i < f.length; i++) f[i] = mask[i] === want ? 0 : INF;
  const pass = (n) => {
    let k = 0;
    v[0] = 0;
    z[0] = -INF;
    z[1] = INF;
    for (let q = 1; q < n; q++) {
      const meet = () => (line[q] + q * q - (line[v[k]] + v[k] * v[k])) / (2 * q - 2 * v[k]);
      let s = meet();
      while (k > 0 && s <= z[k]) {
        k--;
        s = meet();
      }
      k++;
      v[k] = q;
      z[k] = s;
      z[k + 1] = INF;
    }
    k = 0;
    for (let q = 0; q < n; q++) {
      while (z[k + 1] < q) k++;
      d[q] = (q - v[k]) * (q - v[k]) + line[v[k]];
    }
  };
  for (let x = 0; x < gw; x++) {
    for (let y = 0; y < gh; y++) line[y] = f[y * gw + x];
    pass(gh);
    for (let y = 0; y < gh; y++) f[y * gw + x] = d[y];
  }
  for (let y = 0; y < gh; y++) {
    for (let x = 0; x < gw; x++) line[x] = f[y * gw + x];
    pass(gw);
    for (let x = 0; x < gw; x++) f[y * gw + x] = d[x];
  }
  return f;
}

/* Signed distance to the mask's edge, in px: positive inside. */
function signedDistance(mask, gw, gh, cell) {
  const out = distances(mask, 1, gw, gh);
  const inner = distances(mask, 0, gw, gh);
  const g = new Float32Array(gw * gh);
  for (let i = 0; i < g.length; i++) {
    const d = (mask[i] ? Math.sqrt(inner[i]) - 0.5 : 0.5 - Math.sqrt(out[i])) * cell;
    g[i] = Math.max(FAR, Math.min(-FAR, d));
  }
  return g;
}

function smooth({ g, gw, gh }) {
  const t = new Float32Array(g.length);
  for (let round = 0; round < SMOOTHING; round++) {
    for (let y = 0; y < gh; y++) {
      for (let x = 0; x < gw; x++) {
        const i = y * gw + x;
        t[i] = (g[x > 0 ? i - 1 : i] + 2 * g[i] + g[x < gw - 1 ? i + 1 : i]) / 4;
      }
    }
    for (let y = 0; y < gh; y++) {
      for (let x = 0; x < gw; x++) {
        const i = y * gw + x;
        g[i] = (t[y > 0 ? i - gw : i] + 2 * t[i] + t[y < gh - 1 ? i + gw : i]) / 4;
      }
    }
  }
}

/* The outline's segments joined into rings. A ring around fewer than SPECK
   cells is left out, unless it is the largest the topic has. */
function rings(all) {
  const key = (x, y) => Math.round(x * 64) * 1e6 + Math.round(y * 64);
  const segs = all.filter((s) => key(s[0], s[1]) !== key(s[2], s[3]));
  const at = new Map();
  segs.forEach((s, i) => {
    for (const k of [key(s[0], s[1]), key(s[2], s[3])]) {
      if (at.has(k)) at.get(k).push(i);
      else at.set(k, [i]);
    }
  });
  const used = new Uint8Array(segs.length);
  const out = [];
  segs.forEach((first, i0) => {
    if (used[i0]) return;
    used[i0] = 1;
    const ring = [
      [first[0], first[1]],
      [first[2], first[3]],
    ];
    let end = key(first[2], first[3]);
    for (;;) {
      const next = at.get(end).find((i) => !used[i]);
      if (next === undefined) break;
      used[next] = 1;
      const s = segs[next];
      const point = key(s[0], s[1]) === end ? [s[2], s[3]] : [s[0], s[1]];
      ring.push(point);
      end = key(point[0], point[1]);
    }
    out.push({ ring, cells: cellsIn(ring) });
  });
  const largest = out.reduce((a, r) => Math.max(a, r.cells), 0);
  return out.filter((r) => r.cells >= SPECK || r.cells === largest).map((r) => r.ring);
}

function cellsIn(ring) {
  let twice = 0;
  ring.forEach(([x, y], i) => {
    const [nx, ny] = ring[(i + 1) % ring.length];
    twice += x * ny - nx * y;
  });
  return Math.abs(twice) / 2;
}
