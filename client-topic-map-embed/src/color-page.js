/*
 * The page at /topicColorMap/<report id>: every topic and subtopic of a
 * report's stored topic map as nested areas of colour, filling the window, and
 * nothing else. The address:
 *   ?job_id=<id>        one named run's map
 *   ?selection=<rule>   without job_id: the current map under another comment
 *                       rule (load.js SELECTIONS)
 * It asks for the map once, with no credential, and for nothing more: no
 * comment text, no votes. The comments held back from this reader are grey
 * points, as every comment in no topic is.
 *
 * A topic whose name had no room on the map says its name at the foot of the
 * window while it is pointed at or after it is tapped.
 */
import { mapRequest, readTopicMap, TEXT } from "./load.js";
import { drawing } from "./color/draw.js";
import { pathTo, topicTree } from "./color/topics.js";

const FACE = "Roboto, sans-serif";
/* How long the page draws before it lets the browser answer, in ms. */
const SLICE = 24;

const root = document.getElementById("color-map");
const svg = root.querySelector("svg");
const ground = svg.querySelector("[data-part=ground]");
const names = svg.querySelector("[data-part=names]");
const message = root.querySelector("[role=status]");
const unnamed = root.querySelector("[data-part=unnamed]");
const list = root.querySelector("[data-part=list]");

function fromAddress({ pathname, search }) {
  const m = /^\/topicColorMap\/(r?[0-9][0-9A-Za-z]+)/.exec(pathname);
  const q = new URLSearchParams(search);
  return { reportId: m ? m[1] : null, jobId: q.get("job_id"), selection: q.get("selection") };
}

function say(kind, text) {
  root.dataset.state = kind;
  message.textContent = text || "";
  message.hidden = !text;
}

const context = document.createElement("canvas").getContext("2d");
const widths = new Map();
function measure(text, weight) {
  const key = weight + " " + text;
  if (!widths.has(key)) {
    context.font = `${weight} 100px ${FACE}`;
    widths.set(key, context.measureText(text).width);
  }
  return widths.get(key);
}

/* Every topic by name, as a nested list, for a reader who does not see the map. */
function topicList(topics, ids) {
  const ul = document.createElement("ul");
  for (const i of ids) {
    const li = document.createElement("li");
    li.dir = "auto";
    li.textContent = topics[i].name;
    if (topics[i].kids.length) li.append(topicList(topics, topics[i].kids));
    ul.append(li);
  }
  return ul;
}

let tree = null;
let named = new Set();
let run = 0;

/* Draws for the window as it is now; a later call takes over from an earlier one. */
async function draw() {
  const mine = ++run;
  const W = Math.max(320, window.innerWidth);
  const H = Math.max(320, window.innerHeight);
  delete root.dataset.drawn;
  const steps = drawing(tree, W, H, measure);
  for (;;) {
    const until = performance.now() + SLICE;
    let step;
    do {
      step = steps.next();
      if (!step.done && step.value) {
        svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
        ground.innerHTML = step.value.ground;
        names.innerHTML = "";
        say("map", ""); // the loading message stays until there is something to see
        named = new Set(tree.topics.map((t) => t.i)); // not known yet: say nothing
        hush();
      }
    } while (!step.done && performance.now() < until);
    if (step.done) {
      names.innerHTML = step.value.names;
      named = new Set(step.value.placed.map((p) => p.topic));
      root.dataset.drawn = "1";
      return;
    }
    await new Promise((next) => setTimeout(next));
    if (mine !== run) return;
  }
}

function hush() {
  unnamed.hidden = true;
}

function point(event) {
  const at = event.target.closest ? event.target.closest("[data-topic]") : null;
  const topic = at && tree ? tree.topics[Number(at.dataset.topic)] : null;
  if (!topic || named.has(topic.i)) {
    hush();
    return;
  }
  unnamed.textContent = pathTo(tree.topics, topic)
    .map((t) => t.name)
    .join(" › ");
  unnamed.hidden = false;
}

function failed(error) {
  run += 1;
  ground.innerHTML = "";
  names.innerHTML = "";
  hush();
  say("refused", TEXT.undrawable);
  console.error(error);
}

async function main() {
  const request = mapRequest(fromAddress(window.location));
  if (!request) {
    say("none", TEXT.noReport);
    return;
  }
  say("loading", TEXT.loading);
  const answer = await readTopicMap(window.fetch.bind(window), request);
  if (answer.kind !== "map") {
    say(answer.kind, answer.text);
    return;
  }
  try {
    // The names are measured in the page's own face; without it, in the next.
    await Promise.all([450, 600, 700].map((w) => document.fonts.load(`${w} 16px Roboto`))).catch(() => {});
    tree = topicTree(answer.doc);
    list.replaceChildren(
      topicList(
        tree.topics,
        tree.topics.filter((t) => t.up < 0).map((t) => t.i),
      ),
    );
    svg.addEventListener("pointermove", point);
    svg.addEventListener("pointerdown", point);
    svg.addEventListener("pointerleave", (event) => event.pointerType === "mouse" && hush());
    let timer = null;
    window.addEventListener("resize", () => {
      clearTimeout(timer);
      timer = setTimeout(() => draw().catch(failed), 150);
    });
    await draw();
  } catch (error) {
    failed(error);
  }
}

main();
