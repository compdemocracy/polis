/* /collective_statements_polis2_beta/<report id>: every collective statement of
   the report as cards, all together, and a link to the report. */
import { freshnessNotice } from "./freshness.js";
import { statementCards } from "./overview.js";
import { esc } from "./words.js";

export function statementsPage(report, links) {
  return (
    `<main class="stats vals wall"><nav class="crumb"><a href="${links.report}">The report</a></nav>` +
    `<header class="top"><h1>Collective statements</h1><p class="desc">${esc(report.title)}</p></header>${freshnessNotice(report)}${statementCards(report, links)}</main>`
  );
}
