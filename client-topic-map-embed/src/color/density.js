/*
 * Three small functions of the drawing: how many comments lie where, blurred
 * (densityGrid); the outline of a grid at a threshold (contourSegs); and a
 * topic's name without the number the naming stage stores it under
 * (stripNamePrefix). No DOM.
 */

/* The naming stage stores a name as "<level>_<cluster>: name". */
export function stripNamePrefix(name) {
  return String(name == null ? "" : name).replace(/^\d+_\d+:\s*/, "");
}

/*
 * The points (in px) counted on a grid of gw by gh cells of `cell` px whose
 * first cell is the cell (x0, y0), then blurred by three passes of a separable
 * box blur: a near-Gaussian of about sigma px. Returns the grid and its peak.
 */
export function densityGrid({ x, y }, { x0, y0, gw, gh }, cell, sigma) {
  const g = new Float32Array(gw * gh);
  for (let i = 0; i < x.length; i++) {
    const gx = Math.floor(x[i] / cell) - x0;
    const gy = Math.floor(y[i] / cell) - y0;
    if (gx >= 0 && gy >= 0 && gx < gw && gy < gh) g[gy * gw + gx] += 1;
  }
  const rad = blurRadius(sigma, cell);
  const width = 2 * rad + 1;
  const tmp = new Float32Array(gw * gh);
  for (let pass = 0; pass < 3; pass++) {
    for (let y = 0; y < gh; y++) {
      let acc = 0;
      for (let x = -rad; x < gw + rad; x++) {
        if (x + rad < gw) acc += g[y * gw + x + rad];
        if (x - rad - 1 >= 0) acc -= g[y * gw + x - rad - 1];
        if (x >= 0 && x < gw) tmp[y * gw + x] = acc / width;
      }
    }
    for (let x = 0; x < gw; x++) {
      let acc = 0;
      for (let y = -rad; y < gh + rad; y++) {
        if (y + rad < gh) acc += tmp[(y + rad) * gw + x];
        if (y - rad - 1 >= 0) acc -= tmp[(y - rad - 1) * gw + x];
        if (y >= 0 && y < gh) g[y * gw + x] = acc / width;
      }
    }
  }
  let peak = 0;
  for (let i = 0; i < g.length; i++) if (g[i] > peak) peak = g[i];
  return { g, peak };
}

/* The blur reaches three times this many cells from a point. */
export function blurRadius(sigma, cell) {
  return Math.max(1, Math.round(sigma / cell));
}

/* Marching squares: which two edges of a cell each case joins. */
const EDGES = {
  1: "lt",
  2: "tr",
  3: "lr",
  4: "rb",
  5: "ltrb",
  6: "tb",
  7: "lb",
  8: "bl",
  9: "tb",
  10: "trbl",
  11: "rb",
  12: "rl",
  13: "tr",
  14: "lt",
};

/* The outline of a grid at `threshold`, as separate segments
   [x1, y1, x2, y2] in cells. */
export function contourSegs(g, gw, gh, threshold) {
  const segs = [];
  for (let y = 0; y < gh - 1; y++) {
    for (let x = 0; x < gw - 1; x++) {
      const i = y * gw + x;
      const a = g[i];
      const b = g[i + 1];
      const c = g[i + gw + 1];
      const d = g[i + gw];
      const k = (a > threshold ? 1 : 0) | (b > threshold ? 2 : 0) | (c > threshold ? 4 : 0) | (d > threshold ? 8 : 0);
      if (k === 0 || k === 15) continue;
      const at = (from, to) => (threshold - from) / (to - from);
      const point = (edge) => {
        if (edge === "t") return [x + at(a, b), y];
        if (edge === "r") return [x + 1, y + at(b, c)];
        if (edge === "b") return [x + at(d, c), y + 1];
        return [x, y + at(a, d)];
      };
      const edges = EDGES[k];
      for (let e = 0; e < edges.length; e += 2) segs.push([...point(edges[e]), ...point(edges[e + 1])]);
    }
  }
  return segs;
}
