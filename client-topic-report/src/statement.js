/* /report_polis2_beta/<report id>/statement/<topic id>: one collective statement,
   the comment behind every part of it, what had enough consensus and is not in
   it, and how it was generated. */
import { freshnessNotice } from "./freshness.js";
import { commentRows } from "./marks.js";
import { card } from "./parts.js";
import { notUsed } from "./report.js";
import { at, esc, modelName, num, plural, smart } from "./words.js";

export const row = (name, value) => `<div><dt>${name}</dt><dd>${value}</dd></div>`;
export const code = (x) => `<code>${esc(x)}</code>`;
export const took = (made) => Math.max(1, Math.round((made.finished_at_ms - made.started_at_ms) / 1000));
export const seconds = (made) => plural(took(made), "second");
export const thresholdWords = (report) =>
  `A group-informed consensus score of ${report.rule.consensus} or more out of 1, agreeing or disagreeing, with votes from at least ${+(100 * report.rule.group_share).toFixed(2)}% of every group.`;
export const modelWords = (made) => {
  const name = modelName(made.model);
  return (name === made.model ? code(made.model) : `Claude ${esc(name)} (${code(made.model)})`) + `, effort ${esc(made.effort)}, from ${esc(made.provider)}`;
};
const tokens = (made) => `${num(made.output_tokens)} tokens${made.thinking_tokens === null ? "" : `, ${num(made.thinking_tokens)} of them thinking`}`;

/* How one text was generated, from what its job stored with it. */
export function madeRows(made) {
  return (
    row("Job id", code(made.job_id)) +
    row("Model call", "One call, for this text alone") +
    row("Model", modelWords(made)) +
    row("When", `${at(made.started_at_ms)}, ${seconds(made)}`) +
    row("Read", `${num(made.input_tokens)} tokens`) +
    row("Generated", tokens(made)) +
    row("Instructions", `${esc(made.instructions.version)}, SHA-256 ${code(made.instructions.sha256)}`) +
    row("Whole request", `SHA-256 ${code(made.prompt_sha256)}`) +
    row("Written from", `The numbers of this report, SHA-256 ${code(made.numbers_sha256)}`)
  );
}

export function statementPage(report, links, t) {
  const offered = t.statement.offered.length;
  const had = t.included.length;
  const left = notUsed(t);
  const trace = t.statement.sentences
    .flatMap((s) => s.clauses)
    .map((c) => `<li class="tr"><p class="cl">${esc(smart(c.text.trim().replace(/^[,;:]\s*/, "… ")))}</p>${commentRows(report, c.citations.filter((id) => report.byId.has(id)).map((id) => report.byId.get(id)), false)}</li>`)
    .join("");
  const few = left.length < 6;
  const notIn = !left.length
    ? ""
    : `<section class="sec"><h2>Enough consensus to include, not in the statement: ${left.length}</h2><details class="more"${few ? " open" : ""}><summary>${few ? (left.length === 1 ? "The comment" : "The comments") : `All ${left.length}, ${report.byImportance ? "most important" : "most consensus"} first`}</summary>${commentRows(report, left, false)}</details></section>`;
  const first = report.byImportance ? "most important" : "ones with most consensus";
  const given = had > offered ? `The ${offered} ${first} of the ${had} comments with enough consensus to include` : `The ${plural(offered, "comment")} with enough consensus to include`;
  const choosing =
    (had > offered
      ? `At most ${report.rule.statement_most} comments fit in a statement, and ${had} had enough consensus. ${report.byImportance ? `Importance chose: the ${offered} with the largest share of voters who said important.` : `The ${offered} with the most consensus could go in.`}`
      : `At most ${report.rule.statement_most} comments fit in a statement, so all ${offered} could go in.`) + (t.cites.length === offered ? " All are used." : ` ${t.cites.length} ${t.cites.length === 1 ? "is" : "are"} used; the model chose.`);
  // Once a comment was taken out, what is left does not say what the model was given or used.
  const chosen = report.heldBack
    ? row("Since then", `${plural(report.heldBack, "comment")} ${report.heldBack === 1 ? "was" : "were"} taken out of this report, with every sentence that rested on ${report.heldBack === 1 ? "it" : "them"}. This page shows what is left, so it does not say how many comments the model was given or used.`)
    : row("Given", given) + row("Choosing", choosing);
  const reach = `${thresholdWords(report)} A topic needs ${plural(report.rule.statement_least, "such comment")}.${report.heldBack ? "" : ` This one has ${had}.`}`;
  const narrative = t.narrative ? row("Narrative report", `Its own call: ${modelWords(t.narrative.made)}, ${seconds(t.narrative.made)} from ${at(t.narrative.made.started_at_ms)}, ${tokens(t.narrative.made)}`) : "";
  const others = report.statements.length < 2 ? "" : `<nav class="sec oth" aria-label="Collective statements"><h2>The others</h2><ul>${report.statements.map((o) => `<li><a href="${links.statement(o.id)}"${o === t ? ' aria-current="page"' : ""}>${esc(o.name)}</a></li>`).join("")}</ul></nav>`;
  return (
    `<main class="stats vals one"><nav class="crumb"><a href="${links.report}">All collective statements</a></nav>${freshnessNotice(report)}${card(report, links, t, { alone: true })}` +
    `<section class="sec"><h2>Each part and the comment it comes from</h2><ol class="trace">${trace}</ol></section>${notIn}` +
    `<section class="sec"><h2>How this one was generated</h2><dl class="fx">${madeRows(t.statement.made)}` +
    row("Inclusion threshold", reach) +
    chosen +
    row("Checked", "By a program: every part names a comment of this topic that had enough consensus to include.") +
    `${narrative}</dl><p class="nx"><a href="${links.how}">How was this generated?</a> The whole process.</p></section>${others}</main>`
  );
}
