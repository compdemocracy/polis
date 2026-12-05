/* Freshness belongs to the selected numbers capture, not its generated text. */
import { esc, plural } from "./words.js";

const count = (n) => Number.isSafeInteger(n) && n >= 0;
const date = (n) => count(n) && Number.isFinite(new Date(n).getTime());

export function readFreshness(value, readAt) {
  const unknown = { status: "unknown", captured_at_ms: readAt };
  if (!value || !date(value.captured_at_ms) || value.captured_at_ms !== readAt) return unknown;
  if (!["fresh", "stale"].includes(value.status) || !count(value.new_votes) || !count(value.new_comments)) return unknown;
  const changed = value.new_votes > 0 || value.new_comments > 0;
  if (changed !== (value.status === "stale")) return unknown;
  return { status: value.status, captured_at_ms: readAt, new_votes: value.new_votes, new_comments: value.new_comments };
}

export function freshnessNotice(report) {
  const value = readFreshness(report.freshness, report.readAt);
  const when = date(report.readAt) ? new Date(report.readAt).toISOString().replace("T", " ").replace(/\.\d{3}Z$/, " UTC") : null;
  const time = when ? `<time datetime="${esc(new Date(report.readAt).toISOString())}">${esc(when)}</time>` : "an unknown time";
  if (value.status === "unknown") {
    return `<p class="freshness"><strong>Freshness unknown.</strong> Snapshot from ${time}. New vote and comment counts are unavailable.</p>`;
  }
  const votes = plural(value.new_votes, "new vote");
  const comments = plural(value.new_comments, "new comment");
  const status = value.status === "stale" ? "Stale" : "Fresh";
  return `<p class="freshness"><strong>${status}:</strong> ${votes} and ${comments} since ${time}.</p>`;
}
