/*
 * The colours of the map: one hue for each outermost topic, its subtopics in
 * turned and deeper shades of it. In OKLCH: lightness, chroma, hue in degrees.
 * No DOM.
 *
 * - A layer sets lightness and strength: the finer the topic, the deeper.
 * - A subtopic takes its parent's hue and turns it by its place among its
 *   siblings, from left to right; siblings alternate a step darker and lighter.
 * - The ground is white, and no hue falls between orange and green, because
 *   the pale tints of yellow and tan read as cream.
 *
 * Which hue an outermost topic takes follows what the topics hold, never their
 * numbers, their sizes or their places on this map: they take the hues in the
 * order of their earliest comment (the lowest comment id). A comment keeps its
 * id for ever and new comments get higher ones, so when a conversation grows
 * and is mapped again, the hues hold while every outermost topic keeps its
 * earliest comment, and a topic made of new comments comes after the old ones.
 * A hue is a place in that order: holding back one topic's earliest comment, or
 * an outermost topic splitting or merging, can change the hues of several.
 * The stored map carries no identity of a topic from one run to the next; when
 * it does, that identity belongs here instead.
 */
import { byRole, roleOf } from "./topics.js";

export const GROUND = "#ffffff";
export const NO_TOPIC = "#b4b9c1";

/* Green, pink, blue, red, violet: the first five families, in this order. */
const FAMILY = [162, 350, 248, 22, 302];
/* Family hues are taken from this stretch of the circle (382 is 22 again). */
const FAMILY_FROM = 150;
const FAMILY_TO = 382;
/* No hue, of a family or of a subtopic, falls between these. */
const NO_HUE_FROM = 45;
const NO_HUE_TO = 140;

const FILL_L = [0.755, 0.835, 0.905];
const FILL_C = [0.122, 0.092, 0.058];
const SIBLING_L = [0.022, 0.012, 0];
const LINE_L = [0.6, 0.64, 0.66];
const INK_L = [0.22, 0.31, 0.36];
const INK_C = [0.055, 0.11, 0.135];

const turn = (hue) => ((hue % 360) + 360) % 360;

/* n different hues: the five families, then each time the middle of the widest
   gap left. The first hues are the same for every n. */
export function familyHues(n) {
  const hues = FAMILY.slice(0, n);
  const taken = [FAMILY_FROM, FAMILY_TO, ...FAMILY.filter((h) => h >= FAMILY_FROM)];
  while (hues.length < n) {
    taken.sort((a, b) => a - b);
    let widest = 0;
    for (let i = 1; i < taken.length - 1; i++) if (taken[i + 1] - taken[i] > taken[widest + 1] - taken[widest] + 1e-9) widest = i;
    const middle = (taken[widest] + taken[widest + 1]) / 2;
    taken.push(middle);
    hues.push(turn(middle));
  }
  return hues;
}

/* The hue, or the nearest one outside the yellows and tans. */
export function keepOffYellow(hue) {
  const h = turn(hue);
  if (h <= NO_HUE_FROM || h >= NO_HUE_TO) return h;
  return h < (NO_HUE_FROM + NO_HUE_TO) / 2 ? NO_HUE_FROM : NO_HUE_TO;
}

const oklch = (l, c, h) => `oklch(${l.toFixed(3)} ${c.toFixed(3)} ${turn(h).toFixed(1)})`;

/* Per topic: { hue, fill, line, ink, dot }. */
export function topicColors({ topics, layers, x }) {
  const outer = topics.filter((t) => t.up < 0).sort((a, b) => a.first - b.first || a.i - b.i);
  const hues = familyHues(outer.length);
  const hue = new Array(topics.length);
  const tone = new Array(topics.length).fill(0);
  outer.forEach((t, j) => {
    hue[t.i] = hues[j];
  });
  const middleX = topics.map((t) => t.points.reduce((s, k) => s + x[k], 0) / Math.max(1, t.points.length));
  const paint = (parent) => {
    const siblings = parent.kids.slice().sort((a, b) => middleX[a] - middleX[b]);
    const n = siblings.length;
    siblings.forEach((i, j) => {
      const t = topics[i];
      const spread = t.layer > 0 ? 26 : n > 3 ? 30 : 16;
      hue[i] = hue[parent.i] + (n > 1 ? (j / (n - 1) - 0.5) * spread : 0);
      tone[i] = n > 1 ? (j % 2 ? 1 : -1) : 0;
      paint(t);
    });
  };
  outer.forEach(paint);
  return topics.map((t) => {
    const role = roleOf(t.layer, layers);
    const h = keepOffYellow(hue[t.i]);
    return {
      hue: h,
      fill: oklch(byRole(role, FILL_L) + tone[t.i] * byRole(role, SIBLING_L), byRole(role, FILL_C), h),
      line: oklch(byRole(role, LINE_L), 0.13, h),
      ink: oklch(byRole(role, INK_L), byRole(role, INK_C), h),
      dot: oklch(0.56, 0.13, h),
    };
  });
}
