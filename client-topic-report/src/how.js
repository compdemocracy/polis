/* /report_polis2_beta/<report id>/how: what ran, in order, from what the report
   itself records. Nothing is said here that the document or its contract does
   not hold, but for the last step, which is true of any report. */
import { freshnessNotice } from "./freshness.js";
import { code, seconds, thresholdWords, took } from "./statement.js";
import { at, day, esc, list, modelName, num, plural } from "./words.js";

const table = (head, rows) => `<div class="tw"><table><thead><tr>${head.map((h) => `<th>${h}</th>`).join("")}</tr></thead><tbody>${rows.map((r) => `<tr>${r.map((d) => `<td>${d}</td>`).join("")}</tr>`).join("")}</tbody></table></div>`;
const models = (texts) => list([...new Set(texts.map((t) => modelName(t.made.model)))].map(esc));

/* The file of github.com/compdemocracy/polis whose instructions and request wrote a
   text, by the SHA-256 of those instructions (what the text's job stored with it),
   at a commit where they are, and the lines that hold them. A text whose
   instructions are not here is linked to nothing. */
const REPOSITORY = "https://github.com/compdemocracy/polis/blob";
export const PROMPT_FILES = {
  "158027984b82be6a149f9fbbddcf21fe9e900fef308d871b2c32de92d6b1668a": { path: "queue-rs/polis-topic-map/src/report_text.rs", commit: "e9e1196d440377a4bb5936ccc6b499c7ae0defbe", lines: "L102-L171" },
};
/* The links of a step, each file once; none unless every text of the step is traced. */
export function promptLinks(texts) {
  const files = [...new Set(texts.map((t) => t.made.instructions.sha256))].map((sha) => PROMPT_FILES[sha]);
  if (!files.length || files.some((f) => !f)) return "";
  return files.map((f) => `<a href="${REPOSITORY}/${f.commit}/${f.path}#${f.lines}">${esc(f.path)}</a>`).join("<br>");
}

export function howPage(report, links) {
  const steps = [];
  const step = (title, ...paragraphs) => steps.push([title, paragraphs.filter(Boolean).map((p) => (p.startsWith("<div") ? p : `<p>${p}</p>`)).join("")]);
  const { submitted, moderated_out: out, waiting } = report.submitted;
  const accepted = report.comments.length + report.heldBack;

  step(
    "People wrote comments and voted",
    `${num(report.people)} people voted${report.dates ? `, ${report.dates}` : ""}. ${plural(submitted, "comment")} ${submitted === 1 ? "was" : "were"} submitted. Moderators left out ${num(out)}${waiting ? `; ${num(waiting)} had not been looked at` : ""}. This report uses ${accepted === 1 ? "the one" : `the ${num(accepted)}`} that participants were shown, as they stood on ${at(report.readAt)}.`,
    report.heldBack ? `Since then ${plural(report.heldBack, "comment")} ${report.heldBack === 1 ? "was" : "were"} taken out of it, with every sentence that rested on ${report.heldBack === 1 ? "it" : "them"}. The shares and the order are as they were worked out, with ${report.heldBack === 1 ? "it" : "them"}.` : "",
  );
  if (report.groups.length) {
    step(
      "The math put people in groups",
      `Polis’s math projects the votes to two dimensions (PCA) and forms the groups (k-means). ${num(report.grouped)} people were placed, in ${plural(report.groups.length, "group")}: ${list(report.groups.map((g) => `${esc(g.label)} with ${num(g.members)}`))}.${report.math ? ` The result used is update ${report.math.tick}.` : ""}`,
    );
  }
  const layers = new Set(report.topics.map((t) => t.level)).size;
  step(
    "Topic identification",
    `Each comment’s words became numbers (an embedding), and comments that say similar things were clustered${layers > 1 ? " at several levels of detail, so a topic can sit inside another" : ""}. Two clusters with exactly the same comments are one topic here, which leaves ${plural(report.topicsMade, "topic")}.`,
    `Job id ${code(report.run.job_id)}${report.run.created_at ? `, ${day(Date.parse(report.run.created_at))}` : ""}.${report.run.topic_model && report.run.topic_model !== "none" ? ` The topics were named by ${esc(modelName(report.run.topic_model))}.` : ""}`,
  );
  step(
    "Topic statistics",
    report.byImportance
      ? "<b>Important:</b> the share of votes on a topic’s comments where the voter also said important. The topics are in that order."
      : `Nobody said a comment was important to them, so the topics are in the order of their ${report.groups.length ? "consensus, for or against" : "votes"}.`,
    report.groups.length && `<b>Group-informed consensus:</b> for each group, (agree + 1) ÷ (agree + disagree + 2), then the average over the groups. A pass does not count. A topic’s is the average of its comments’.`,
    report.groups.length && `<b>The inclusion threshold:</b> ${thresholdWords(report).replace(/^A/, "a")} ${num(report.comments.filter((c) => c.kind === "yes" || c.kind === "no").length)} of the ${plural(report.comments.length, "comment")} reach it.`,
    report.groups.length && `<b>When more reach it than fit:</b> at most ${num(report.rule.statement_most)} comments fit in a statement. ${report.byImportance ? "Importance chooses them: the share of a comment’s voters who said important." : "Those with the most consensus go in."}`,
  );
  if (report.difference) {
    const { made, offered } = report.difference;
    step(
      "Narrative generation: group differences",
      `Model: ${esc(modelName(made.model))}`,
      promptLinks([report.difference]),
      `One call for all groups together, from ${report.heldBack ? "the comments of two kinds" : plural(offered.length, "comment")}: those the math chose as most representative of each group, and those the groups are furthest apart on. ${at(made.started_at_ms)}, ${seconds(made)}, ${num(made.output_tokens)} tokens generated. Job id ${code(made.job_id)}.`,
    );
  }
  if (report.narratives.length) {
    step(
      "Narrative generation: narrative reports",
      `Model: ${models(report.narratives.map((t) => t.narrative))}`,
      promptLinks(report.narratives.map((t) => t.narrative)),
      "One call for each topic, from that topic’s comments.",
      table(["Topic", "Comments", "Time", "Tokens generated"], report.narratives.map((t) => [esc(t.name), num(t.comments.length), `${num(took(t.narrative.made))} s`, num(t.narrative.made.output_tokens)])),
    );
  }
  if (report.statements.length) {
    step(
      "Narrative generation: collective statements",
      `Model: ${models(report.statements.map((t) => t.statement))}`,
      promptLinks(report.statements.map((t) => t.statement)),
      `One call for each statement, from the comments that could go in. Each statement’s own page says ${report.heldBack ? "more. The counts are of the comments still in this report" : "what was used"}.`,
      table(["Statement", "Enough consensus to include", "Could go in", "In it"], report.statements.map((t) => [`<a href="${links.statement(t.id)}">${esc(t.name)}</a>`, num(t.included.length), num(t.statement.offered.length), num(t.cites.length)])),
    );
  }
  if (report.models.length) {
    step(
      null,
      `By a program, for every text: each part names the comments it rests on, and they are comments it was allowed to use.${report.statements.length ? " For a statement, every one had enough consensus to include." : ""}${report.difference ? " For how the groups differ, what each part claims a group did is what the group’s votes say." : ""} A text that fails is not shown.`,
    );
    step(null, "The groups, the topics and the counts would come out the same, or nearly. The sentences would not. A model asked again words it differently, and may choose other comments.");
  }
  const items = steps.map(([title, body], i) => `<li id="step-${i + 1}">${title ? `<h2>${title}</h2>` : ""}${body}</li>`).join("");
  return (
    `<main class="stats vals how"><nav class="crumb">${report.statements.length ? `<a href="${links.statements}">All collective statements</a>` : `<a href="${links.report}">The report</a>`}</nav>` +
    `<header class="top"><h1>How was this generated?</h1><p class="desc">${esc(report.title)}</p></header>${freshnessNotice(report)}<ol class="steps2">${items}</ol></main>`
  );
}
