/*
 * The page's addresses, its two requests, and what each answer means. No DOM,
 * so the tests run in Node. Nothing is sent with a credential: a report is
 * public to whoever has its id.
 *
 * 1. The report, once (again only while the route is too busy to answer):
 *      GET /api/v3/delphi/topicReport?report_id=<id>
 * 2. The stored topic map of the run the report names, once, when a narrative
 *    report is first opened: only for where its comments sit. Without it the
 *    small map beside the narrative is left out and nothing else changes.
 *      GET /api/v3/delphi/topicMap?report_id=<id>&job_id=<run>
 */
export const PAGE = "report_polis2_beta";
/* The page of the report's collective statements, as cards, all together. */
export const STATEMENTS_PAGE = "collective_statements_polis2_beta";
export const REPORT_PATH = "/api/v3/delphi/topicReport";
export const MAP_PATH = "/api/v3/delphi/topicMap";
export const SCHEMA = "polis-topic-report/1";

export const TEXT = {
  none: "No topic report is stored for this conversation yet.",
  noReport: "There is no report at this address.",
  noStatement: "There is no collective statement at this address.",
  busy: "Too many requests for the topic report just now. Reload the page in a moment.",
  tooLarge: "The topic report of this conversation is too large to send.",
  unreadable: "The stored topic report of this conversation could not be read.",
  failed: "The topic report could not be loaded.",
  undrawable: "The topic report could not be drawn.",
};

/* /report_polis2_beta/<report id>                        everything
   /report_polis2_beta/<report id>/statement/<topic id>   one collective statement
   /report_polis2_beta/<report id>/how                    how this was generated
   /collective_statements_polis2_beta/<report id>         every collective statement */
export function fromAddress(pathname) {
  const all = new RegExp(`^/${STATEMENTS_PAGE}/(r?[0-9][0-9A-Za-z]+)/*$`).exec(pathname || "");
  if (all) return { reportId: all[1], view: "statements", topic: null };
  const m = new RegExp(`^/${PAGE}/(r?[0-9][0-9A-Za-z]+)(?:/(.*))?$`).exec(pathname || "");
  if (!m) return { reportId: null, view: "report", topic: null };
  const rest = (m[2] || "").replace(/\/+$/, "");
  const statement = /^statement\/([0-9]+_[0-9]+)$/.exec(rest);
  if (statement) return { reportId: m[1], view: "statement", topic: statement[1] };
  if (rest === "how") return { reportId: m[1], view: "how", topic: null };
  return { reportId: m[1], view: "report", topic: null };
}

export function addresses(reportId) {
  const report = `/${PAGE}/${reportId}`;
  return { report, how: `${report}/how`, statement: (topicId) => `${report}/statement/${topicId}`, statements: `/${STATEMENTS_PAGE}/${reportId}` };
}

export async function getJson(fetchFn, url) {
  let response;
  try {
    response = await fetchFn(url, { credentials: "omit", headers: { Accept: "application/json" } });
  } catch (e) {
    return null;
  }
  try {
    return { status: response.status, body: await response.json() };
  } catch (e) {
    return { status: response.status, body: null };
  }
}

/* { doc } or { text }: a report to draw, or the one line the page says instead. */
export function answerToState(status, body) {
  if (status === 200) {
    if (body && body.schema === SCHEMA) return { doc: body };
    if (body && body.reason === "not_stored") return { text: TEXT.none };
    return { text: TEXT.failed };
  }
  // Any other 404 is Node's, which is what the address answers while the route is off.
  if (status === 404) return { text: body && body.message === "Could not find conversation for report_id" ? TEXT.noReport : TEXT.none };
  if (status === 422) return { text: TEXT.tooLarge };
  if (status === 503) return { text: TEXT.busy };
  if (status === 500 && body && body.message === "polis_err_topic_report_unreadable") return { text: TEXT.unreadable };
  return { text: TEXT.failed };
}

/* The route answers 503 when it is full, which can be just after a deploy, and
   asks to be asked again in a second. So twice more, each later than the last
   and not all readers at once; then the page says so. */
const AGAIN_MS = [1000, 3000];
const pause = (ms) => new Promise((done) => setTimeout(done, ms));

export async function readReport(fetchFn, reportId, wait = pause) {
  if (!reportId) return { text: TEXT.noReport };
  const url = `${REPORT_PATH}?${new URLSearchParams({ report_id: reportId })}`;
  let answer = await getJson(fetchFn, url);
  for (const ms of AGAIN_MS) {
    if (!answer || answer.status !== 503) break;
    await wait(ms * (1 + Math.random()));
    answer = await getJson(fetchFn, url);
  }
  return answer ? answerToState(answer.status, answer.body) : { text: TEXT.failed };
}

/* Where each comment sits on the run's map: a Map of comment id to [x, y], or
   null when the route does not answer with the map of that run. */
export async function readPlaces(fetchFn, reportId, jobId) {
  const answer = await getJson(fetchFn, `${MAP_PATH}?${new URLSearchParams({ report_id: reportId, job_id: jobId })}`);
  const points = answer && answer.status === 200 && answer.body && answer.body.points;
  if (!points || !Array.isArray(points.id) || !Array.isArray(points.x) || !Array.isArray(points.y)) return null;
  const places = new Map();
  points.id.forEach((id, i) => {
    if (Number.isInteger(id) && Number.isFinite(points.x[i]) && Number.isFinite(points.y[i])) places.set(id, [points.x[i], points.y[i]]);
  });
  return places.size ? places : null;
}
