//! From the compiled queries' results and the stop rule's metrics to the
//! printed tables and the verdict. Everything printed is a count, a share, a
//! duration or a test statistic: never a request id, a conversation or
//! statement number, a participant or text.
use crate::aws::{Row, Window};
use crate::route::{Kind, ROW_LIMIT, Route, STOPPED};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Each query's rows, or why there are none (not run, refused).
pub type Results = BTreeMap<String, Result<Vec<Row>, String>>;
/// Each metric's datapoints (epoch seconds, value), or why there are none.
pub type Metrics = BTreeMap<String, Result<Vec<(i64, f64)>, String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// A stop mark: remove the shadow.
    Stop,
    TooLittle,
    /// No stop, enough evidence, and a criterion missed: examine before the
    /// flip.
    Examine,
}

impl Verdict {
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::Pass => 0,
            Verdict::Stop => 1,
            Verdict::TooLittle => 2,
            Verdict::Examine => 4,
        }
    }
    pub(crate) fn text(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Stop => "STOP",
            Verdict::TooLittle => "TOO LITTLE EVIDENCE",
            Verdict::Examine => "EXAMINE",
        }
    }
}

/// How one criterion came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Pass,
    /// Missed: examine before the flip.
    Miss,
    /// A stop on its own: a status disagreement, a vote read back with the
    /// other sign, a would-be failure, the stop rule.
    Stop,
    /// Below the evidence bar.
    Short,
    /// Could not be evaluated (a query refused or not run, no metric).
    NotEvaluated,
    /// Reported, with no threshold.
    Info,
}

impl Mark {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Mark::Pass => "pass",
            Mark::Miss => "MISS",
            Mark::Stop => "STOP",
            Mark::Short => "too little evidence",
            Mark::NotEvaluated => "not evaluated",
            Mark::Info => "reported",
        }
    }
}

pub struct Criterion {
    pub name: &'static str,
    pub value: String,
    pub mark: Mark,
}

pub struct Report {
    pub text: String,
    pub criteria: Vec<Criterion>,
    pub verdict: Verdict,
}

impl Report {
    pub fn mark(&self, name: &str) -> Option<Mark> {
        self.criteria
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.mark)
    }
}

pub struct Inputs<'a> {
    pub route: Route,
    pub window: Window,
    pub results: &'a Results,
    pub metrics: &'a Metrics,
}

pub(crate) fn num(row: &Row, key: &str) -> Option<f64> {
    row.get(key).and_then(|v| v.trim().parse::<f64>().ok())
}
pub(crate) fn count(row: &Row, key: &str) -> u64 {
    num(row, key)
        .map(|v| v.max(0.0).round() as u64)
        .unwrap_or(0)
}
pub(crate) fn text<'r>(row: &'r Row, key: &str) -> &'r str {
    row.get(key).map(String::as_str).unwrap_or("")
}
pub(crate) fn sum(rows: &[Row], key: &str, keep: impl Fn(&Row) -> bool) -> u64 {
    rows.iter().filter(|r| keep(r)).map(|r| count(r, key)).sum()
}
pub(crate) fn share(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 * 100.0 / whole as f64)
}
pub(crate) fn pct(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{v:.2} %"),
        None => "n/a".into(),
    }
}
pub(crate) fn ms(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{v:.1} ms"),
        None => "n/a".into(),
    }
}
/// A status, or the empty group Logs Insights reports when there is none. A
/// number that is not an HTTP status is not printed as one.
pub(crate) fn status(row: &Row, key: &str) -> String {
    match num(row, key) {
        Some(v) if (100.0..=599.0).contains(&v) => format!("{}", v.round() as i64),
        Some(_) => "other".into(),
        None => "none".into(),
    }
}
/// A reason as the shadow writes one: lower-case letters and underscores.
/// Anything else in that field is not printed.
pub(crate) fn class_word(word: &str) -> &str {
    if !word.is_empty()
        && word.len() <= 40
        && word.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        word
    } else {
        "(not a reason word)"
    }
}
const WOULD: [&str; 3] = ["would_serve", "would_hand_back", "would_fail"];

/// The design's numbers for the week.
pub(crate) mod bar {
    pub const MIRROR_P99_MS: f64 = 5.0;
    pub const MIRROR_MAX_MS: f64 = 60.0;
    pub const COVERAGE: f64 = 99.5;
    pub const ADMITTED: u64 = 5000;
    pub const CONVERSATIONS: u64 = 50;
    pub const NODE_VOTE: f64 = 99.9;
    pub const COUNTS: f64 = 99.5;
    pub const EXHAUSTION: f64 = 99.9;
    pub const MEMBERSHIP: f64 = 98.0;
    pub const ADMISSION_P99_MS: f64 = 100.0;
    pub const TOTAL_P99_MS: f64 = 400.0;
    pub const DEGRADED: f64 = 1.0;
    // The stop rule.
    pub const DB_CPU: f64 = 60.0;
    pub const STOP_MIRROR_P99_MS: f64 = 10.0;
    pub const STOP_MIRROR_MAX_MS: f64 = 60.0;
    /// The fewest copies in an hour whose p99 the stop rule judges. A p99
    /// says how long the slowest one copy in a hundred was held; in an hour
    /// of fewer than 100 copies that is less than one copy, and the p99 is
    /// the hour's slowest copy (99 copies: the 99th of 99). From 100 it is
    /// set by more than one copy (the 99th of 100). An hour of fewer cannot
    /// stop by its own p99; its slowest copy is still held to
    /// `STOP_MIRROR_MAX_MS`, as every copy is, and the hours of fewer are
    /// judged together, by the same minimum: from 100 copies between them.
    pub const STOP_MIRROR_MIN_COPIES: u64 = 100;
    /// The percentile the hold's bound is set on. The p99 of a set of copies
    /// is above 10 ms exactly when more than 100 - 99 = 1 % of them were held
    /// above 10 ms (by nearest rank, the p99 of n copies is the copy of rank
    /// ceil(0.99 n), above which lie floor(n / 100) copies). That is how the
    /// hours of fewer than 100 copies are judged together: the share of
    /// their copies above 10 ms, more than 1 % a stop.
    pub const STOP_MIRROR_PERCENTILE: u64 = 99;
    pub const LB_RATIO: f64 = 1.2;
    pub const LB_FLOOR_S: f64 = 0.1;
    pub const SUSTAINED_HOURS: u32 = 3;
    pub const VOTE_P99_RATIO: f64 = 1.2;
    pub const VOTE_P99_FLOOR_MS: f64 = 50.0;
    pub const VOTE_MIN_PER_HOUR: u64 = 20;
    /// The bands of votes an hour within which rule 5 compares Node's vote
    /// p99, by each band's fewest: 20 to 99, 100 to 299, 300 to 999, 1,000
    /// or more. Node's vote p99 falls as an hour gets busier and is about
    /// the same within each band from week to week: in the weeks of
    /// 2026-11-05 and 2026-11-12, medians of 216 and 206 ms under 100 votes
    /// an hour, 209 and 203 ms from 100, 186 and 194 ms from 300, 142 and
    /// 153 ms from 1,000. Comparing an hour with the same hour a week
    /// earlier set quiet hours beside a surge and read the difference in
    /// volume as a slowdown. Half-decade bands keep hours of an ordinary
    /// week in each (51 and 43, 69 and 56, 33 and 42, 3 and 17 in those
    /// weeks) while the p99 between bands differs by up to 60 ms. The first
    /// is `VOTE_MIN_PER_HOUR`: an hour of fewer is not judged.
    pub const VOTE_BANDS: [u64; 4] = [VOTE_MIN_PER_HOUR, 100, 300, 1_000];
    /// The fewest hours of the week before in a band whose median p99 rule
    /// 5 judges that band's hours by. The median of one hour is that hour,
    /// and of two their mean: one slow hour of the week before set the bar,
    /// and three busy hours at 500 ms, where 142 ms is usual, read as within
    /// it against a single hour of 600 ms. The median of three is the middle
    /// one, which no single slow or fast hour sets. With fewer, the band has
    /// no comparable baseline.
    pub const VOTE_BAND_MIN_HOURS: usize = 3;
    /// Rule 5 also sets an hour beside the same hour a week earlier, when
    /// neither had more than this many times the other's votes. Node's vote
    /// p99 falls as an hour gets busier, by at most 23 ms each time the
    /// votes double, between the typical volumes of the bands in the weeks
    /// of 2026-11-05 and 2026-11-12 (from 300 to 999 votes to 1,000 or
    /// more: 186 to 142 ms over 4.1 times the votes, and 194 to 153 ms over
    /// 3.4 times). Within a factor of 2 the volume alone moves the p99 by
    /// less than half the rule's 50 ms floor; at a factor of 4 it would be
    /// about the floor itself. The false stop of the week of 2026-11-12 set
    /// quiet hours beside surge hours of ten times their votes.
    pub const VOTE_ALIKE_RATIO: u64 = 2;
    pub const VOTE_5XX_MIN: u64 = 10;
    pub const VOTE_5XX_RATIO: f64 = 3.0;
    /// Percentage points (the shares are in percent).
    pub const VOTE_5XX_POINTS: f64 = 0.5;
    /// The share of a window's datapoints a metric must have been read for
    /// before the stop rule says anything from it, in percent. CloudWatch
    /// answers a wrong resource name, and a span older than it keeps a
    /// period for, with no datapoints and no error.
    pub const METRIC_READ: u64 = 95;
}

/// Whether `have` datapoints are too few to speak for a window that should
/// hold `expected` of them (0 when the window is not known, as for saved
/// results reported without one: then only "none at all" can be told).
fn too_few(have: usize, expected: i64) -> bool {
    have == 0 || (expected > 0 && (have as u64) * 100 < expected as u64 * bar::METRIC_READ)
}

/// The verdict a report's criteria give: a stop first, then too little
/// evidence (a count short of its minimum, or a criterion not evaluated),
/// then a miss to examine, else a pass.
pub(crate) fn verdict_of(criteria: &[Criterion]) -> Verdict {
    if criteria.iter().any(|c| c.mark == Mark::Stop) {
        Verdict::Stop
    } else if criteria
        .iter()
        .any(|c| matches!(c.mark, Mark::Short | Mark::NotEvaluated))
    {
        Verdict::TooLittle
    } else if criteria.iter().any(|c| c.mark == Mark::Miss) {
        Verdict::Examine
    } else {
        Verdict::Pass
    }
}

/// A query's rows for a report section, or why the section has none: not
/// run, refused, or returned as many rows as Logs Insights returns at most,
/// in which case the result may be cut off and nothing is reported from it.
pub(crate) fn section_rows<'a>(results: &'a Results, name: &str) -> Result<&'a [Row], String> {
    match results.get(name) {
        Some(Ok(rows)) if rows.len() >= ROW_LIMIT => Err(format!(
            "{name}: {ROW_LIMIT} rows, the most Logs Insights returns; the result may be cut off"
        )),
        Some(Ok(rows)) => Ok(rows.as_slice()),
        Some(Err(why)) => Err(format!("{name}: {why}")),
        None => Err(format!("{name}: not run")),
    }
}

/// The copy's hold on the participant's connection, from the copies' hourly
/// rows, in milliseconds.
#[derive(Clone, Debug)]
pub(crate) struct Hold {
    /// The largest hourly p99 and the largest copy, over every hour: the
    /// copy's cost.
    pub(crate) p99: f64,
    pub(crate) max: f64,
    /// The hours of at least `bar::STOP_MIRROR_MIN_COPIES` copies, and the
    /// largest p99 among them: what the stop rule judges.
    pub(crate) judged: usize,
    pub(crate) judged_p99: Option<f64>,
    /// The hours of fewer, and the slowest of their p99s with its copies and
    /// its hour: reported, never judged one by one.
    pub(crate) thin: usize,
    pub(crate) thin_worst: Option<(f64, u64, String)>,
    /// The copies of those hours, and those of them held above the stop
    /// rule's p99 bound when every one of their rows counts them: what the
    /// stop rule judges them by together.
    pub(crate) thin_copies: u64,
    pub(crate) thin_over: Option<u64>,
    /// Those hours' copies held above the copy's cost bound
    /// (`bar::MIRROR_P99_MS`) when every one of their rows counts them: what
    /// the criterion judges them by together.
    pub(crate) thin_over_cost: Option<u64>,
    /// The copies held above the stop rule's p99 bound over the window, when
    /// every hour's row counts them.
    pub(crate) over: Option<u64>,
}

impl Hold {
    fn of(hours: &[Row]) -> Self {
        let p99 = |row: &Row| num(row, "p99_s").map(|s| s * 1000.0);
        let max = |rows: &mut dyn Iterator<Item = f64>| rows.fold(0.0, f64::max);
        let (judged, thin): (Vec<&Row>, Vec<&Row>) = hours
            .iter()
            .partition(|row| count(row, "n") >= bar::STOP_MIRROR_MIN_COPIES);
        let thin_worst = thin
            .iter()
            .filter_map(|row| p99(row).map(|p| (p, *row)))
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(p, row)| {
                let hour = crate::time::parse(text(row, "hour"))
                    .map(crate::time::format)
                    .unwrap_or_else(|_| "an hour not named".into());
                (p, count(row, "n"), hour)
            });
        let over = |row: &Row| num(row, "over").map(|n| n.max(0.0).round() as u64);
        let over_cost = |row: &Row| num(row, "over_cost").map(|n| n.max(0.0).round() as u64);
        Hold {
            p99: max(&mut hours.iter().filter_map(p99)),
            max: max(&mut hours.iter().filter_map(|row| num(row, "max_s"))) * 1000.0,
            judged: judged.len(),
            judged_p99: (!judged.is_empty())
                .then(|| max(&mut judged.iter().filter_map(|row| p99(row)))),
            thin: thin.len(),
            thin_worst,
            thin_copies: thin.iter().map(|row| count(row, "n")).sum(),
            thin_over: thin.iter().map(|row| over(row)).sum(),
            thin_over_cost: thin.iter().map(|row| over_cost(row)).sum(),
            over: hours.iter().map(over).sum(),
        }
    }

    /// The count of copies above the bound, as printed.
    fn over_text(&self) -> String {
        match self.over {
            Some(n) => n.to_string(),
            None => "not counted (an hour's row without the count)".into(),
        }
    }
}

/// Section 2, the same for every route: what became of each copy, and how
/// long the copy held the participant's connection.
pub(crate) fn copy_section(
    out: &mut String,
    add: &mut impl FnMut(&'static str, String, Mark),
    mirror: Result<&[Row], String>,
    hours: Result<&[Row], String>,
) -> Option<Hold> {
    let _ = writeln!(out, "\n2. The copy (nginx)");
    let mut hold: Option<Hold> = None;
    match mirror {
        Ok(mirror) => {
            let copied_row = |row: &Row| {
                text(row, "mirror_upstream_status")
                    .bytes()
                    .any(|b| b.is_ascii_digit())
            };
            let all = sum(mirror, "n", |_| true);
            let copied = sum(mirror, "n", copied_row);
            let skipped = sum(mirror, "n", |row| {
                !copied_row(row) && status(row, "mirror_status") == "204"
            });
            let absent = sum(mirror, "n", |row| {
                !copied_row(row) && status(row, "mirror_status") != "204"
            });
            let up = |code: &str| {
                sum(mirror, "n", |row| {
                    text(row, "mirror_upstream_status") == code
                })
            };
            let _ = writeln!(
                out,
                "   copies logged                                    {all}"
            );
            let _ = writeln!(
                out,
                "   copied (an upstream status)                      {copied} ({})",
                pct(share(copied, all))
            );
            let _ = writeln!(
                out,
                "   not copied: outside the 1..9999-byte bound       {skipped}"
            );
            let _ = writeln!(
                out,
                "   not copied: the shadow's host absent             {absent}"
            );
            let _ = writeln!(
                out,
                "   the shadow answered 204 / refused 502 / timed out 504: {} / {} / {}",
                up("204"),
                up("502"),
                up("504")
            );
            add(
                "copied share",
                pct(share(copied, all)),
                if all > 0 {
                    Mark::Info
                } else {
                    Mark::NotEvaluated
                },
            );
        }
        Err(why) => {
            let _ = writeln!(out, "   unavailable: {why}");
            add("copied share", why, Mark::NotEvaluated);
        }
    }
    match hours {
        Ok(hours) if !hours.is_empty() => {
            let of = Hold::of(hours);
            let _ = writeln!(
                out,
                "   the copy's hold: largest hourly p99 {}, largest {} ({} hours)",
                ms(Some(of.p99)),
                ms(Some(of.max)),
                hours.len()
            );
            hold = Some(of);
        }
        Ok(_) => {
            let _ = writeln!(out, "   the copy's hold: no copies");
        }
        Err(why) => {
            let _ = writeln!(out, "   the copy's hold unavailable: {why}");
        }
    }
    match hold.as_ref() {
        Some(h) => {
            let (value, mark) = cost(h);
            add("the copy's cost", value, mark);
        }
        None => add("the copy's cost", "no copies".into(), Mark::NotEvaluated),
    }

    hold
}

/// The copy's cost, judged as stop rule 2 judges the hold, at the
/// criterion's bound: the p99 of each hour of at least
/// `bar::STOP_MIRROR_MIN_COPIES` copies at most `bar::MIRROR_P99_MS`; the
/// hours of fewer taken together, once they hold that many copies between
/// them, with at most 1 % of their copies above it (their pooled p99 within
/// it); and every copy within `bar::MIRROR_MAX_MS`. An hour of fewer than 100
/// copies is not judged by its own p99, which is its slowest copy: a week of
/// busy hours at 5.0 ms read MISS for one hour of 18 copies whose slowest was
/// held 21 ms. A known miss is a miss; otherwise a count the quiet hours need
/// and their rows do not carry (results saved before they counted it) leaves
/// the criterion not evaluated.
pub(crate) fn cost(h: &Hold) -> (String, Mark) {
    let min = bar::STOP_MIRROR_MIN_COPIES;
    let above_share = 100 - bar::STOP_MIRROR_PERCENTILE;
    let busy_miss = h.judged_p99.is_some_and(|p| p > bar::MIRROR_P99_MS);
    let mut parts = vec![match h.judged_p99 {
        Some(p) => format!(
            "largest hourly p99 {} in the {} hours of at least {min} copies",
            ms(Some(p)),
            h.judged
        ),
        None => format!("no hour of at least {min} copies"),
    }];
    let mut pooled_miss = false;
    let mut not_counted = false;
    if h.thin > 0 {
        let together = format!(
            "the {} hours of fewer together {} copies",
            h.thin, h.thin_copies
        );
        parts.push(if h.thin_copies < min {
            format!("{together}, too few for a p99")
        } else {
            match h.thin_over_cost {
                Some(over) => {
                    pooled_miss = over * 100 > h.thin_copies * above_share;
                    format!(
                        "{together}, {over} above {} ms ({}; more than {above_share} % misses)",
                        bar::MIRROR_P99_MS,
                        pct(share(over, h.thin_copies))
                    )
                }
                None => {
                    not_counted = true;
                    format!(
                        "{together}, copies above {} ms not counted (an hour's row without the count)",
                        bar::MIRROR_P99_MS
                    )
                }
            }
        });
    }
    parts.push(format!("largest {}", ms(Some(h.max))));
    let mark = if busy_miss || pooled_miss || h.max > bar::MIRROR_MAX_MS {
        Mark::Miss
    } else if not_counted {
        Mark::NotEvaluated
    } else {
        Mark::Pass
    };
    (parts.join("; "), mark)
}

/// The copies nginx logged and did not send, from a join's counts: outside
/// the body bound (nginx's status for the copy 204), and the shadow's host
/// absent (any other status). Each is the copies nginx logged with that
/// status less the copied ones among them; the logged with another status
/// are all the logged less those with 204.
pub(crate) fn not_sent(all: &impl Fn(&str) -> u64) -> (u64, u64) {
    let (mirrored_204, copied_204) = (all("mirrored_204"), all("copied_204"));
    let mirrored_other = all("mirrored").saturating_sub(mirrored_204);
    let copied_other = all("copied").saturating_sub(copied_204);
    (
        mirrored_204.saturating_sub(copied_204),
        mirrored_other.saturating_sub(copied_other),
    )
}

/// Section 3, the same for every route: Node's status and time as nginx saw
/// them.
pub(crate) fn edge_section(out: &mut String, noun: &str, edge: Result<&[Row], String>) {
    let _ = writeln!(
        out,
        "\n3. Node's answers to shadowed {noun}, as nginx saw them"
    );
    match edge {
        Ok(edge) => {
            let mut by: Vec<(String, u64)> = edge
                .iter()
                .map(|row| (status(row, "edge_status"), count(row, "n")))
                .collect();
            by.sort();
            for (code, n) in &by {
                let _ = writeln!(out, "   status {code:<6} {n}");
            }
            if let Some(ok) = edge.iter().find(|row| status(row, "edge_status") == "200") {
                let _ = writeln!(
                    out,
                    "   Node's time on 200s: p50 {}, p99 {}, largest {}",
                    ms(num(ok, "node_p50_s").map(|s| s * 1000.0)),
                    ms(num(ok, "node_p99_s").map(|s| s * 1000.0)),
                    ms(num(ok, "node_max_s").map(|s| s * 1000.0))
                );
            }
        }
        Err(why) => {
            let _ = writeln!(out, "   unavailable: {why}");
        }
    }
}

pub fn build(inputs: &Inputs) -> Report {
    match inputs.route.kind {
        Kind::Votes { node_line } => build_votes(inputs, node_line),
        Kind::Comments => crate::report_comments::build(inputs),
    }
}

fn build_votes(inputs: &Inputs, node_line: &'static str) -> Report {
    let mut out = String::new();
    let mut criteria: Vec<Criterion> = vec![];
    let mut add = |name: &'static str, value: String, mark: Mark| {
        criteria.push(Criterion { name, value, mark })
    };
    let rows = |name: &str| section_rows(inputs.results, name);
    let r = inputs.route;
    let _ = writeln!(out, "polis-shadow: {} ({})", r.route, r.shadow);
    let _ = writeln!(
        out,
        "window: {} to {} (UTC, end excluded)",
        crate::time::format(inputs.window.from_s),
        crate::time::format(inputs.window.to_s)
    );

    // ---- Lines.
    let _ = writeln!(out, "\n1. Lines in the window");
    let mut edge_lines = None;
    match rows("lines") {
        Ok(lines) => {
            for (message, label) in [
                ("shadow_edge", "nginx, each shadowed vote (shadow_edge)"),
                ("shadow_mirror", "nginx, each copy (shadow_mirror)"),
                (node_line, "Node, each handler reply"),
                ("http_request", "Node, access lines with a request id"),
                (
                    "shadow_observation",
                    "the shadow, each copy (shadow_observation)",
                ),
            ] {
                // Node's access line is written "http_request http_request".
                let n = sum(lines, "lines", |row| {
                    let m = text(row, "message");
                    m == message
                        || (message == "http_request" && crate::query::ACCESS_LINE.contains(&m))
                });
                if message == "shadow_edge" {
                    edge_lines = Some(n);
                }
                let _ = writeln!(out, "   {label:<48} {n}");
            }
        }
        Err(why) => {
            let _ = writeln!(out, "   unavailable: {why}");
        }
    }

    // ---- The copy.
    let hold = copy_section(&mut out, &mut add, rows("mirror"), rows("mirror_hours"));

    // ---- Node as nginx saw it.
    edge_section(&mut out, "votes", rows("edge"));

    // ---- The shadow's observations.
    let _ = writeln!(out, "\n4. The shadow's observations");
    let mut admitted_total = None;
    match rows("observations") {
        Ok(obs) => {
            let outcome = |row: &Row| text(row, "outcome").to_owned();
            let observed = sum(obs, "n", |row| WOULD.contains(&text(row, "outcome")));
            let admitted = sum(obs, "n", |row| {
                WOULD.contains(&text(row, "outcome")) && text(row, "admitted") == "1"
            });
            admitted_total = Some(admitted);
            for o in [
                "would_serve",
                "would_hand_back",
                "would_fail",
                "shed",
                "not_observed",
            ] {
                let n = sum(obs, "n", |row| outcome(row) == o);
                let _ = writeln!(out, "   {o:<20} {n}");
            }
            // Copies the shadow was still observing when it was stopped:
            // no would-be answer, so in no class below; printed when any.
            let stopped = sum(obs, "n", |row| outcome(row) == STOPPED);
            if stopped > 0 {
                let _ = writeln!(
                    out,
                    "   {STOPPED:<20} {stopped} (cut when the shadow stopped; not observed)"
                );
                let mut stages: BTreeMap<String, u64> = BTreeMap::new();
                for row in obs.iter().filter(|row| outcome(row) == STOPPED) {
                    *stages.entry(text(row, "reason").to_owned()).or_default() += count(row, "n");
                }
                for (stage, n) in stages {
                    let _ = writeln!(out, "   stopped ({}): {n}", class_word(&stage));
                }
            }
            let _ = writeln!(
                out,
                "   admitted {admitted} of {observed} observed ({})",
                pct(share(admitted, observed))
            );
            add(
                "admitted share",
                format!(
                    "{} ({admitted} of {observed})",
                    pct(share(admitted, observed))
                ),
                if observed > 0 {
                    Mark::Info
                } else {
                    Mark::NotEvaluated
                },
            );
            let mut reasons: BTreeMap<String, u64> = BTreeMap::new();
            for row in obs
                .iter()
                .filter(|row| text(row, "outcome") == "would_hand_back")
            {
                *reasons.entry(text(row, "reason").to_owned()).or_default() += count(row, "n");
            }
            let mut reasons: Vec<_> = reasons.into_iter().collect();
            reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let _ = writeln!(out, "   hand-back reasons:");
            for (reason, n) in &reasons {
                let reason = if reason.is_empty() {
                    "(none given)"
                } else {
                    class_word(reason)
                };
                let _ = writeln!(out, "     {reason:<26} {n}");
            }
            let mut shed: BTreeMap<String, u64> = BTreeMap::new();
            for row in obs.iter().filter(|row| text(row, "outcome") == "shed") {
                *shed.entry(text(row, "reason").to_owned()).or_default() += count(row, "n");
            }
            for (reason, n) in shed {
                let _ = writeln!(out, "   shed ({}): {n}", class_word(&reason));
            }
            let mut statuses: BTreeMap<String, u64> = BTreeMap::new();
            for row in obs
                .iter()
                .filter(|row| WOULD.contains(&text(row, "outcome")))
            {
                *statuses.entry(status(row, "status")).or_default() += count(row, "n");
            }
            let _ = writeln!(out, "   would-be statuses:");
            for (code, n) in &statuses {
                let _ = writeln!(out, "     {code:<6} {n}");
            }
            // CORS refusals are the prelude's 500 and stay out of the would-be
            // failures; they are reported on their own.
            let cors = sum(obs, "n", |row| {
                text(row, "outcome") == "would_fail" && text(row, "reason") == "cors"
            });
            let fails = sum(obs, "n", |row| {
                text(row, "outcome") == "would_fail" && text(row, "reason") != "cors"
            });
            let admitted_5xx = sum(obs, "n", |row| {
                text(row, "admitted") == "1"
                    && WOULD.contains(&text(row, "outcome"))
                    && text(row, "reason") != "cors"
                    && num(row, "status").is_some_and(|s| s >= 500.0 && s != 502.0)
            });
            let _ = writeln!(
                out,
                "   would_fail {fails} (CORS refusals, not counted: {cors}); admitted would-be 5xx other than 502: {admitted_5xx}"
            );
            add(
                "would-be failures",
                format!(
                    "would_fail {fails}, admitted would-be 5xx {admitted_5xx} (CORS refusals {cors}, not counted)"
                ),
                if fails == 0 && admitted_5xx == 0 {
                    Mark::Pass
                } else {
                    Mark::Stop
                },
            );
            // Admitted would-be 200s: the readback, the follow-on, membership.
            let served = |row: &Row| {
                text(row, "admitted") == "1"
                    && text(row, "outcome") == "would_serve"
                    && status(row, "status") == "200"
            };
            let by = |key: &str, value: &str| {
                sum(obs, "n", |row| served(row) && text(row, key) == value)
            };
            let served_n = sum(obs, "n", served);
            let (same, ambiguous, different, absent) = (
                by("node_vote", "same"),
                by("node_vote", "ambiguous"),
                by("node_vote", "different"),
                by("node_vote", "absent"),
            );
            let unavailable = by("node_vote", "unavailable");
            let unchecked = by("node_vote", "not_checked");
            let closed_same = sum(obs, "n", |row| {
                text(row, "admitted") == "1"
                    && status(row, "status") == "403"
                    && text(row, "node_vote") == "same"
            });
            let _ = writeln!(
                out,
                "   Node's stored vote, read back (admitted would-be 200s, {served_n}): same {same}, ambiguous {ambiguous}, different {different}, absent {absent}, unavailable {unavailable}, not checked {unchecked}"
            );
            let _ = writeln!(
                out,
                "   would-be 403 (closed) that Node stored: {closed_same}"
            );
            // Over every admitted would-be 200, so a readback that never ran
            // (unavailable, not checked) counts against the share.
            let agree = share(same + ambiguous, served_n);
            add(
                "node_vote",
                format!(
                    "different {different}; same or ambiguous {} of {served_n} admitted would-be 200s ({} read back); would-be 403 stored by Node {closed_same}",
                    pct(agree),
                    same + ambiguous + different + absent
                ),
                if different > 0 {
                    Mark::Stop
                } else if served_n == 0 {
                    Mark::NotEvaluated
                } else if agree.is_some_and(|a| a >= bar::NODE_VOTE) && closed_same == 0 {
                    Mark::Pass
                } else {
                    Mark::Miss
                },
            );
            let (complete, none, degraded) = (
                by("follow_on", "complete"),
                by("follow_on", "absent"),
                by("follow_on", "degraded"),
            );
            let _ = writeln!(
                out,
                "   next statement (admitted would-be 200s): selected {complete}, none left {none}, degraded {degraded}"
            );
            let (hit, miss, new, revote, none_prev) = (
                by("prev", "hit"),
                by("prev", "miss"),
                by("prev", "new"),
                by("prev", "revote"),
                by("prev", "none"),
            );
            let _ = writeln!(
                out,
                "   membership: hit {hit}, miss {miss}, new {new}, revote {revote}, none (first here, or the other box) {none_prev}"
            );
            let membership = share(hit, hit + miss);
            add(
                "membership",
                format!(
                    "hit {} of hit and miss ({hit} / {})",
                    pct(membership),
                    hit + miss
                ),
                match membership {
                    None => Mark::NotEvaluated,
                    Some(m) if m >= bar::MEMBERSHIP => Mark::Pass,
                    Some(_) => Mark::Miss,
                },
            );
            let timeouts = sum(obs, "n", |row| text(row, "reason") == "admission_timeout");
            let degraded_share = share(degraded, served_n);
            add(
                "follow-on and admission",
                format!(
                    "degraded {} of admitted would-be 200s; admission_timeout {timeouts}",
                    pct(degraded_share)
                ),
                match degraded_share {
                    None => Mark::NotEvaluated,
                    Some(d) if d <= bar::DEGRADED && timeouts == 0 => Mark::Pass,
                    Some(_) => Mark::Miss,
                },
            );
        }
        Err(why) => {
            let _ = writeln!(out, "   unavailable: {why}");
            for name in [
                "admitted share",
                "would-be failures",
                "node_vote",
                "membership",
                "follow-on and admission",
            ] {
                add(name, "unavailable (section 4)".into(), Mark::NotEvaluated);
            }
        }
    }
    // With no admitted copy Logs Insights returns no row at all: zero.
    let conversations = rows("conversations")
        .ok()
        .map(|rows| rows.first().map_or(0, |row| count(row, "conversations")));
    match (admitted_total, conversations) {
        (Some(admitted), Some(conversations)) => {
            let _ = writeln!(
                out,
                "   admitted observations span {conversations} conversations"
            );
            add(
                "evidence volume",
                format!("{admitted} admitted across {conversations} conversations"),
                if admitted >= bar::ADMITTED && conversations >= bar::CONVERSATIONS {
                    Mark::Pass
                } else {
                    Mark::Short
                },
            );
        }
        _ => add("evidence volume", "unavailable".into(), Mark::NotEvaluated),
    }

    // ---- Joined with Node.
    let _ = writeln!(out, "\n5. Joined with Node by request id");
    match rows("join") {
        Ok(join) => join_section(&mut out, &mut add, join, edge_lines, node_line),
        Err(why) => {
            let _ = writeln!(out, "   unavailable: {why}");
            for name in [
                "coverage",
                "status agreement",
                "remaining and total",
                "exhaustion and presence",
            ] {
                add(name, "unavailable (section 5)".into(), Mark::NotEvaluated);
            }
        }
    }

    // ---- Latency.
    let _ = writeln!(
        out,
        "\n6. The shadow's latency on admitted copies (append excluded)"
    );
    match rows("latency").map(|rows| rows.first().cloned()) {
        Ok(Some(l)) => {
            let get = |k: &str| num(&l, k);
            let _ = writeln!(
                out,
                "   queue p99 {}; admission p50 {}, p99 {}, largest {}; selection p50 {}, p99 {}; total p50 {}, p99 {}, largest {}; readback p99 {} s",
                ms(get("queue_p99")),
                ms(get("admission_p50")),
                ms(get("admission_p99")),
                ms(get("admission_max")),
                ms(get("selection_p50")),
                ms(get("selection_p99")),
                ms(get("total_p50")),
                ms(get("total_p99")),
                ms(get("total_max")),
                get("readback_p99")
                    .map(|v| format!("{v:.1}"))
                    .unwrap_or_else(|| "n/a".into())
            );
            match (get("admission_p99"), get("total_p99")) {
                (Some(a), Some(t)) => add(
                    "writer latency",
                    format!("admission p99 {}, total p99 {}", ms(Some(a)), ms(Some(t))),
                    if a <= bar::ADMISSION_P99_MS && t <= bar::TOTAL_P99_MS {
                        Mark::Pass
                    } else {
                        Mark::Miss
                    },
                ),
                _ => add(
                    "writer latency",
                    "no admitted copies".into(),
                    Mark::NotEvaluated,
                ),
            }
        }
        Ok(None) => add(
            "writer latency",
            "no admitted copies".into(),
            Mark::NotEvaluated,
        ),
        Err(why) => {
            let _ = writeln!(out, "   unavailable: {why}");
            add("writer latency", why, Mark::NotEvaluated);
        }
    }

    // ---- The stop rule.
    let _ = writeln!(out, "\n7. The stop rule");
    stop_rule(
        &mut out,
        &mut add,
        inputs.results,
        inputs.metrics,
        hold,
        &StopWords {
            by: crate::query::Key::Hour,
            what: "vote",
            route: r.route,
            lines: "node_votes",
            bands: &bar::VOTE_BANDS,
        },
        crate::route::stop_span(inputs.window),
    );

    // ---- Criteria and verdict.
    let verdict = verdict_of(&criteria);
    let _ = writeln!(out, "\n8. Criteria for the week");
    for c in &criteria {
        let _ = writeln!(out, "   {:<26} {:<20} {}", c.name, c.mark.text(), c.value);
    }
    let _ = writeln!(out, "\nWhat this cannot compare:");
    for limit in LIMITS {
        let _ = writeln!(out, "   - {limit}");
    }
    let _ = writeln!(out, "\nVERDICT: {}", verdict.text());
    Report {
        text: out,
        criteria,
        verdict,
    }
}

/// The comparison's limits, printed with every report.
const LIMITS: &[&str] = &[
    "The drawn statement, and how the draws are weighted: the shadow's line names no statement (a statement number beside a conversation number and a time picks out a participant's public vote), so neither the picks nor their distribution are compared. Whether a statement was served, the two counts and membership are.",
    "Membership detects only a candidate set that is too small; about half of next votes land on the other box (prev none).",
    "A math generation change between Node's pick and the shadow's is not excluded (the shadow line carries no tick age).",
    "Node's topical picks are excluded from every next-statement comparison.",
    "Latency and the degraded share leave out the append, which observe mode does not run (optimistic); the shadow's reads run beside Node's own pick (its database load is pessimistic).",
    "Not covered: append contention, 202 unknown, 406 duplicates, the star write, notification state, the no-more-comments row, hand-back replay, mixed routing and retries, drain on stop, what clients do with the writer's answers.",
    "Not copied: requests that miss the exact location (case, trailing slash), bodies outside 1 to 9999 bytes; a copy carries no query string.",
    "CORS refusals are reported on their own and are not counted as would-be failures.",
];

fn join_section(
    out: &mut String,
    add: &mut impl FnMut(&'static str, String, Mark),
    join: &[Row],
    edge_lines: Option<u64>,
    node_line: &'static str,
) {
    let all = |key: &str| sum(join, key, |_| true);
    let votes = all("votes");
    let repeated = all("repeated");
    let _ = writeln!(
        out,
        "   shadowed votes (one nginx line in the window) {votes}; ids with a line repeated {repeated}; Node lines with no nginx line {}",
        all("without_edge")
    );
    // The second stage's total of nginx lines must equal the one-stage count
    // (a line exactly on the window's end second may fall on either side),
    // or the account's Logs Insights did not run the two stages as written.
    let joined_lines = all("edge_lines");
    if let Some(edge) = edge_lines
        && joined_lines.abs_diff(edge) > 2 + edge / 1000
    {
        let why = format!(
            "the two-stage total of nginx lines ({joined_lines}) does not match the one-stage count ({edge}); the joined comparison is withheld"
        );
        let _ = writeln!(out, "   {why}");
        for name in [
            "coverage",
            "status agreement",
            "remaining and total",
            "exhaustion and presence",
        ] {
            add(name, "withheld (section 5)".into(), Mark::NotEvaluated);
        }
        return;
    }
    let copied = all("copied");
    let covered = all("covered");
    let (not_copied, host_absent) = not_sent(&all);
    // A copy nginx answered itself (the shadow's host absent: a shadow that
    // is down) is a copy the shadow should have seen.
    let expected = copied + host_absent;
    let _ = writeln!(
        out,
        "   copied {copied}, answered 204 {}, the shadow's host absent {host_absent}, outside the body bound {}, no copy line {}; observed lines for copied votes {covered} ({} of copied and host-absent)",
        all("answered"),
        not_copied,
        all("no_mirror"),
        pct(share(covered, expected))
    );
    let stopped = all("stopped");
    if stopped > 0 {
        let _ = writeln!(
            out,
            "   copied votes whose observation was cut when the shadow stopped {stopped} (a stopped line; not counted as observed)"
        );
    }
    let coverage = share(covered, expected);
    add(
        "coverage",
        format!(
            "{} of copied votes, a down shadow included ({covered} / {expected})",
            pct(coverage)
        ),
        match coverage {
            None => Mark::NotEvaluated,
            Some(c) if c >= bar::COVERAGE => Mark::Pass,
            Some(_) => Mark::Miss,
        },
    );
    let _ = writeln!(
        out,
        "   Node: {} replies from the handler ({}), {} refused before it (access line only); Node's status differs from nginx's on {} replies and {} access lines",
        all("node_replied"),
        node_line,
        all("node_refused_early"),
        all("node_edge_mismatch"),
        all("http_edge_mismatch")
    );
    // Status agreement on admitted copies the shadow would serve (200, 400,
    // 403). Node's status is its handler's (vote_reply) where it replied,
    // else nginx's view (a refusal before the handler). Two classes are not
    // compared: the participant went away (nginx 499; Node's handler may
    // still have finished), and a 5xx nginx answered with no reply from
    // Node's handler (Node down or cut off). A Node 500 after the vote was
    // stored (the shadow's 200 with Node's row read back) is its own class.
    let node_status = |row: &Row| {
        let handler = status(row, "node_st");
        if handler == "none" {
            status(row, "edge_st")
        } else {
            handler
        }
    };
    let gone = |row: &Row| status(row, "edge_st") == "499";
    let nginx_only = |row: &Row| {
        !gone(row) && status(row, "node_st") == "none" && status(row, "edge_st").starts_with('5')
    };
    let serving = |row: &Row| matches!(status(row, "rust_st").as_str(), "200" | "400" | "403");
    let compared_row = |row: &Row| serving(row) && !gone(row) && !nginx_only(row);
    let went_away = sum(join, "admitted_n", |row| serving(row) && gone(row));
    let nginx_answered = sum(join, "admitted_n", |row| serving(row) && nginx_only(row));
    let compared = sum(join, "admitted_n", compared_row);
    let agree = sum(join, "admitted_n", |row| {
        compared_row(row) && node_status(row) == status(row, "rust_st")
    });
    let stored_then_500 = |row: &Row| node_status(row) == "500" && status(row, "rust_st") == "200";
    let after_store = sum(join, "same", |row| {
        compared_row(row) && stored_then_500(row)
    });
    let disagree = compared.saturating_sub(agree + after_store);
    let _ = writeln!(
        out,
        "   status on admitted would-serve copies: agree {agree} of {compared}; Node 500 after storing the vote {after_store}; disagree {disagree}; not compared: the participant went away (499) {went_away}, nginx answered 5xx without Node's handler {nginx_answered}"
    );
    let mut pairs: Vec<(String, String, u64)> = join
        .iter()
        .filter(|row| compared_row(row) && node_status(row) != status(row, "rust_st"))
        .map(|row| {
            let n = count(row, "admitted_n").saturating_sub(if stored_then_500(row) {
                count(row, "same")
            } else {
                0
            });
            (node_status(row), status(row, "rust_st"), n)
        })
        .filter(|p| p.2 > 0)
        .collect();
    pairs.sort();
    for (node, rust, n) in &pairs {
        let _ = writeln!(out, "     Node {node:<6} shadow {rust:<6} {n}");
    }
    add(
        "status agreement",
        format!(
            "{} ({agree} / {compared}); Node 500 after store {after_store}; disagree {disagree}; went away {went_away}, nginx-only 5xx {nginx_answered} (not compared)",
            pct(share(agree, compared))
        ),
        if compared == 0 {
            Mark::NotEvaluated
        } else if disagree == 0 {
            Mark::Pass
        } else {
            Mark::Stop
        },
    );
    // The next statement, where Node's handler and the shadow both answered
    // 200 (whether or not the participant stayed for the reply).
    let both_200 = |row: &Row| status(row, "node_st") == "200" && status(row, "rust_st") == "200";
    let s = |key: &str| sum(join, key, both_200);
    let topical = s("node_topical");
    let both_next = s("both_next");
    let both_none = s("both_none");
    let rust_none = s("rust_none_only");
    let node_none = s("node_none_only");
    let comparable = both_next + both_none + rust_none + node_none;
    let _ = writeln!(
        out,
        "   next statement where both answered 200: both a statement {both_next}, both none left {both_none}, only the shadow none {rust_none}, only Node none {node_none}; Node topical picks excluded {topical}; the shadow degraded {}",
        s("follow_degraded")
    );
    let presence = share(both_next + both_none, comparable);
    add(
        "exhaustion and presence",
        format!("{} of {comparable}", pct(presence)),
        match presence {
            None => Mark::NotEvaluated,
            Some(p) if p >= bar::EXHAUSTION => Mark::Pass,
            Some(_) => Mark::Miss,
        },
    );
    let (remaining, total) = (s("remaining_equal"), s("total_equal"));
    let _ = writeln!(
        out,
        "   remaining equal {remaining} of {both_next} ({}); total equal {total} of {both_next} ({})",
        pct(share(remaining, both_next)),
        pct(share(total, both_next))
    );
    let (rs, ts) = (share(remaining, both_next), share(total, both_next));
    add(
        "remaining and total",
        format!("remaining {}, total {} of {both_next}", pct(rs), pct(ts)),
        match (rs, ts) {
            (Some(a), Some(b)) if a >= bar::COUNTS && b >= bar::COUNTS => Mark::Pass,
            (Some(_), Some(_)) => Mark::Miss,
            _ => Mark::NotEvaluated,
        },
    );
}

/// The longest run of consecutive breached spans, `step` seconds apart.
fn longest_run(hours: &[(i64, bool)], step: i64) -> u32 {
    let (mut best, mut run, mut last) = (0, 0, None);
    for &(t, breach) in hours {
        run = match (breach, last) {
            (false, _) => 0,
            (true, Some(prev)) if t - prev == step && run > 0 => run + 1,
            (true, _) => 1,
        };
        last = Some(t);
        best = best.max(run);
    }
    best
}

/// One span of Node's access lines for a route: its start, requests, 5xx
/// and p99 in milliseconds.
type Hour = (i64, u64, u64, Option<f64>);

/// A count with thousands set apart, as the report prints a band.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The middle of a set of p99s (of two middles, their mean), or none.
fn median(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

/// Rule 5 by volume. Each hour of the window with at least the first band's
/// requests is judged against two figures of the week before, and is
/// breached when it is above either by the rule's margin (more than 20 %
/// and more than 50 ms): its band's typical hour, the median p99 of the week
/// before's hours in the band, when the band holds at least
/// `bar::VOTE_BAND_MIN_HOURS` of them; and the same hour a week earlier,
/// when neither hour had more than `bar::VOTE_ALIKE_RATIO` times the
/// other's requests. Three breached hours in a row stop. An hour with
/// neither figure is not judged. A band with fewer baseline hours has no
/// comparable baseline, which is neither a pass nor a stop, so the rule
/// reads "not evaluated" for it. An hour of fewer requests than the first
/// band is not judged, as before.
fn latency_by_volume(
    out: &mut String,
    now: &[Hour],
    before: &[Hour],
    bands: &[u64],
    what: &str,
    fired: &mut Vec<String>,
    thin: &mut Vec<String>,
) {
    const WEEK: i64 = 7 * 86_400;
    let band_of = |n: u64| bands.iter().rposition(|&least| n >= least);
    let label = |b: usize| match bands.get(b + 1) {
        Some(next) => format!("{} to {} {what}s", thousands(bands[b]), thousands(next - 1)),
        None => format!("{} or more {what}s", thousands(bands[b])),
    };
    let breach =
        |p99: f64, r: f64| p99 > r * bar::VOTE_P99_RATIO && p99 - r > bar::VOTE_P99_FLOOR_MS;
    let alike = |n: u64, n0: u64| n.max(n0) <= bar::VOTE_ALIKE_RATIO * n.min(n0);
    let mut baseline: Vec<Vec<f64>> = vec![vec![]; bands.len()];
    for &(_, n, _, p99) in before {
        if let (Some(b), Some(p99)) = (band_of(n), p99) {
            baseline[b].push(p99);
        }
    }
    let reference: Vec<Option<f64>> = baseline
        .iter()
        .map(|p| {
            if p.len() >= bar::VOTE_BAND_MIN_HOURS {
                median(p)
            } else {
                None
            }
        })
        .collect();
    // Each band's hours in the window and, of them, the ones breached
    // against the band; the hours compared with the same hour a week
    // earlier and, of them, the breached ones.
    let mut tally = vec![(0usize, 0usize); bands.len()];
    let (mut same, mut same_breached) = (0usize, 0usize);
    let mut quiet = 0usize;
    let mut hours: Vec<(i64, bool)> = vec![];
    for &(t, n, _, p99) in now {
        match (band_of(n), p99) {
            (Some(b), Some(p99)) => {
                tally[b].0 += 1;
                let by_band = reference[b].map(|r| breach(p99, r));
                let by_hour =
                    before
                        .iter()
                        .find(|h| h.0 == t - WEEK)
                        .and_then(|&(_, n0, _, p0)| {
                            let p0 = p0?;
                            (n0 >= bands[0] && alike(n, n0)).then(|| breach(p99, p0))
                        });
                tally[b].1 += usize::from(by_band == Some(true));
                if let Some(breached) = by_hour {
                    same += 1;
                    same_breached += usize::from(breached);
                }
                if by_band.is_some() || by_hour.is_some() {
                    hours.push((t, by_band == Some(true) || by_hour == Some(true)));
                }
            }
            _ if n > 0 => quiet += 1,
            _ => {}
        }
    }
    let judgeable = tally.iter().any(|t| t.0 > 0);
    if !judgeable || baseline.iter().all(Vec::is_empty) {
        // Not one hour holds enough requests in both weeks: the rule
        // compared nothing, and "0 of 0" is not a rule that held.
        let _ = writeln!(
            out,
            "   5. {what} p99 (Node's duration_ms): no hour holds {} requests in both weeks; the rule is not evaluated",
            bands[0]
        );
        thin.push(format!("{what} p99"));
        return;
    }
    let run = longest_run(&hours, 3600);
    let _ = writeln!(
        out,
        "   5. {what} p99 (Node's duration_ms), each hour against the week before's hours of as many {what}s (the median of their p99s, from {} hours) and against the same hour a week earlier at alike volume: {} of {} hours more than 20 % and 50 ms above either, longest run {run}; stops at {} in a row",
        bar::VOTE_BAND_MIN_HOURS,
        hours.iter().filter(|h| h.1).count(),
        hours.len(),
        bar::SUSTAINED_HOURS
    );
    for (b, &(n, breached)) in tally.iter().enumerate() {
        if n == 0 {
            continue;
        }
        match reference[b] {
            Some(r) => {
                let _ = writeln!(
                    out,
                    "      {}: {n} hours against the median {} of {} hours, {breached} above",
                    label(b),
                    ms(Some(r)),
                    baseline[b].len()
                );
            }
            None => {
                let had = match baseline[b].len() {
                    0 => "no hour of the week before in the band".to_owned(),
                    1 => format!(
                        "only 1 hour of the week before in the band, fewer than {}",
                        bar::VOTE_BAND_MIN_HOURS
                    ),
                    k => format!(
                        "only {k} hours of the week before in the band, fewer than {}",
                        bar::VOTE_BAND_MIN_HOURS
                    ),
                };
                let _ = writeln!(
                    out,
                    "      {}: {n} hours; no comparable baseline ({had}): not judged",
                    label(b)
                );
                thin.push(format!(
                    "{what} p99 for {} (no comparable baseline)",
                    label(b)
                ));
            }
        }
    }
    let _ = writeln!(
        out,
        "      the same hour a week earlier, where neither hour had more than {} times the other's {what}s: {same} hours compared, {same_breached} above",
        bar::VOTE_ALIKE_RATIO
    );
    if quiet > 0 {
        let _ = writeln!(
            out,
            "      fewer than {} {what}s: {quiet} hours, not judged",
            bands[0]
        );
    }
    if run >= bar::SUSTAINED_HOURS {
        fired.push(format!("{what} p99, sustained"));
    }
}

/// What the stop rule's two request rules are called for a route.
pub(crate) struct StopWords {
    /// The span Node's latency is compared over: an hour, or for a route
    /// too quiet for an hour to hold 20 requests, a day.
    pub by: crate::query::Key,
    /// "vote" or "comment".
    pub what: &'static str,
    /// The route, as nginx writes it.
    pub route: &'static str,
    /// The name of the query of Node's access lines for the route by hour.
    pub lines: &'static str,
    /// The volume bands rule 5 compares a span within, by each band's
    /// fewest requests (`bar::VOTE_BANDS`); none: the same span a week
    /// earlier.
    pub bands: &'static [u64],
}

pub(crate) fn stop_rule(
    out: &mut String,
    add: &mut impl FnMut(&'static str, String, Mark),
    results: &Results,
    metrics: &Metrics,
    hold: Option<Hold>,
    words: &StopWords,
    window: Window,
) {
    let StopWords {
        by,
        what,
        route,
        lines,
        bands,
    } = *words;
    let (step, unit, column) = match by {
        crate::query::Key::Day => (86_400, "day", "day"),
        _ => (3600, "hour", "hour"),
    };
    const WEEK: i64 = 7 * 86_400;
    let _ = writeln!(
        out,
        "   read over {} to {}; rules 3, 4 and 5 against the same span a week earlier, {} to {}",
        crate::time::format(window.from_s),
        crate::time::format(window.to_s),
        crate::time::format(window.from_s - WEEK),
        crate::time::format(window.to_s - WEEK)
    );
    let mut fired: Vec<String> = vec![];
    let mut missing: Vec<String> = vec![];
    // Read, with too few datapoints for the window to say the rule held.
    let mut thin: Vec<String> = vec![];
    let series = |name: &str| -> Option<&[(i64, f64)]> {
        match metrics.get(name) {
            Some(Ok(points)) => Some(points.as_slice()),
            _ => None,
        }
    };
    // 1. Database CPU, two consecutive 5-minute averages above 60 %.
    let span_s = window.to_s - window.from_s;
    match series("db_cpu") {
        // No datapoint, or too few for the window, is a metric not read:
        // never "no", which would pass a rule nothing was read for.
        Some(cpu)
            if too_few(cpu.len(), span_s / 300)
                && !cpu.windows(2).any(|w| {
                    w[1].0 - w[0].0 == 300 && w[0].1 > bar::DB_CPU && w[1].1 > bar::DB_CPU
                }) =>
        {
            let _ = writeln!(
                out,
                "   1. database CPU: {} of the window's {} five-minute averages were read; the rule is not evaluated",
                cpu.len(),
                span_s / 300
            );
            thin.push("database CPU".into());
        }
        Some(cpu) => {
            let peak = cpu.iter().map(|p| p.1).fold(0.0, f64::max);
            let pair = cpu
                .windows(2)
                .any(|w| w[1].0 - w[0].0 == 300 && w[0].1 > bar::DB_CPU && w[1].1 > bar::DB_CPU);
            let _ = writeln!(
                out,
                "   1. database CPU: largest 5-minute average {peak:.1} %; two consecutive above {} %: {}",
                bar::DB_CPU,
                if pair { "yes" } else { "no" }
            );
            if pair {
                fired.push("database CPU".into());
            }
        }
        None => missing.push("database CPU".into()),
    }
    // 2. The copy's hold: the p99 of an hour of at least 100 copies above
    // 10 ms; the p99 of the hours of fewer, taken together, above 10 ms
    // (more than 1 % of their copies above it), once they hold 100 copies
    // between them; or any copy above 60 ms. The copies held above 10 ms in
    // the window are counted beside the verdict.
    let min = bar::STOP_MIRROR_MIN_COPIES;
    match &hold {
        Some(h) => {
            let above_share = 100 - bar::STOP_MIRROR_PERCENTILE;
            // The quiet hours together: none; too few for a p99; their
            // copies above the bound not counted; or that count, and whether
            // it is more than the share a p99 leaves above it.
            let pooled = (h.thin > 0).then(|| {
                if h.thin_copies < min {
                    None
                } else {
                    Some(
                        h.thin_over
                            .map(|o| (o, o * 100 > h.thin_copies * above_share)),
                    )
                }
            });
            let pooled_breach = matches!(pooled, Some(Some(Some((_, true)))));
            let breach = h.judged_p99.is_some_and(|p| p > bar::STOP_MIRROR_P99_MS)
                || pooled_breach
                || h.max > bar::STOP_MIRROR_MAX_MS;
            let judged = match h.judged_p99 {
                Some(p) => format!(
                    "largest hourly p99 {} in the {} hours of at least {min} copies",
                    ms(Some(p)),
                    h.judged
                ),
                None => format!("no hour of at least {min} copies to judge a p99 by"),
            };
            let _ = writeln!(
                out,
                "   2. the copy's hold: {judged}, largest copy {}, copies above {} ms in the window {}: {}",
                ms(Some(h.max)),
                bar::STOP_MIRROR_P99_MS,
                h.over_text(),
                if breach {
                    "above the rule"
                } else {
                    "within it"
                }
            );
            if h.thin > 0 {
                let _ = writeln!(
                    out,
                    "      {} hours of fewer than {min} copies, too few for a p99 (it is the hour's slowest copy): reported, not judged{}",
                    h.thin,
                    match &h.thin_worst {
                        Some((p, n, hour)) => format!(
                            "; the slowest of them {} ({n} copies, {hour})",
                            ms(Some(*p))
                        ),
                        None => String::new(),
                    }
                );
            }
            let together = format!("      together, those hours held {} copies", h.thin_copies);
            match pooled {
                None => {}
                Some(None) => {
                    let _ = writeln!(
                        out,
                        "{together}, too few for a p99 (it is their slowest copy): not judged"
                    );
                }
                Some(Some(None)) => {
                    let _ = writeln!(
                        out,
                        "{together}, copies above {} ms not counted (an hour's row without the count): not read",
                        bar::STOP_MIRROR_P99_MS
                    );
                    // Read, but without what the rule needs: "not read" in
                    // the verdict, not a metric missing.
                    thin.push(format!(
                        "the copy's hold in the hours of fewer than {min} copies, together"
                    ));
                }
                Some(Some(Some((over, above)))) => {
                    let _ = writeln!(
                        out,
                        "{together}, {over} of them above {} ms ({}); more than {above_share} % is a p99 above {} ms: {}",
                        bar::STOP_MIRROR_P99_MS,
                        pct(share(over, h.thin_copies)),
                        bar::STOP_MIRROR_P99_MS,
                        if above { "above the rule" } else { "within it" }
                    );
                }
            }
            if breach {
                fired.push("the copy's hold".into());
            }
        }
        None => {
            let _ = writeln!(out, "   2. the copy's hold: no copies");
        }
    }
    // 3. The load balancer's p99 against the same hour a week earlier.
    // 3. The load balancer's p99, sustained: three hours in a row each more
    // than 20 % and more than 100 ms above the same hour a week earlier.
    match (series("lb_p99"), series("lb_p99_previous")) {
        (Some(now), Some(before)) => {
            let hours: Vec<(i64, bool)> = now
                .iter()
                .filter_map(|(t, v)| {
                    before
                        .iter()
                        .find(|(b, _)| *b == t - WEEK)
                        .map(|(_, w)| (*t, *v > w * bar::LB_RATIO && v - w > bar::LB_FLOOR_S))
                })
                .collect();
            let run = longest_run(&hours, 3600);
            if too_few(hours.len(), span_s / 3600) && run < bar::SUSTAINED_HOURS {
                let _ = writeln!(
                    out,
                    "   3. load balancer p99, all routes: {} of the window's {} hours have a p99 in both weeks; the rule is not evaluated",
                    hours.len(),
                    span_s / 3600
                );
                thin.push("load balancer p99".into());
            } else {
                let _ = writeln!(
                    out,
                    "   3. load balancer p99, all routes: {} of {} hours more than 20 % and 100 ms above the same hour a week earlier, longest run {run}; stops at {} in a row",
                    hours.iter().filter(|h| h.1).count(),
                    hours.len(),
                    bar::SUSTAINED_HOURS
                );
                if run >= bar::SUSTAINED_HOURS {
                    fired.push("load balancer p99, sustained".into());
                }
            }
        }
        _ => missing.push("load balancer p99".into()),
    }
    // 4 and 5. Votes, from Node's access lines for every POST /api/v3/votes
    // (not only shadowed ones), against the same span a week earlier.
    // (hour, votes, 5xx, p99 ms) per hour of Node's vote lines.
    let hourly = |name: &str| -> Option<Vec<Hour>> {
        let Some(Ok(rows)) = results.get(name) else {
            return None;
        };
        let mut out: Vec<_> = rows
            .iter()
            .filter_map(|row| {
                let t = crate::time::parse(text(row, column)).ok()?;
                Some((t, count(row, "n"), count(row, "e5"), num(row, "p99_ms")))
            })
            .collect();
        out.sort_by_key(|h| h.0);
        Some(out)
    };
    // A query that returned no line of Node's at all, in the window or in
    // the week before it, read nothing: rules 4 and 5 are then not read,
    // never "within it" on no data.
    let any = |hours: &Option<Vec<Hour>>| {
        hours
            .as_ref()
            .is_some_and(|hours| hours.iter().any(|hour| hour.1 > 0))
    };
    match (hourly(lines), hourly(&format!("{lines}_previous"))) {
        (now, before) if !any(&now) || !any(&before) => {
            if now.is_some() && before.is_some() {
                let _ = writeln!(
                    out,
                    "   4 and 5. {what} errors and {what} p99: Node's access lines for {route} were found in {}; the rules are not evaluated",
                    match (any(&now), any(&before)) {
                        (true, false) => "the window and not in the week before it",
                        (false, true) => "the week before the window and not in it",
                        _ => "neither the window nor the week before it",
                    }
                );
                thin.push(format!("Node's {what} lines"));
            } else {
                missing.push(format!("Node's {what} lines"));
            }
        }
        (Some(now), Some(before)) => {
            // 4. Vote errors over the window: at least 10 Node 5xx on votes,
            // a share more than three times the earlier week's and more than
            // half a percentage point above it.
            let (n, e5) = now.iter().fold((0, 0), |a, h| (a.0 + h.1, a.1 + h.2));
            let (n0, e50) = before.iter().fold((0, 0), |a, h| (a.0 + h.1, a.1 + h.2));
            let rate = share(e5, n).unwrap_or(0.0);
            let rate0 = share(e50, n0).unwrap_or(0.0);
            let errors = e5 >= bar::VOTE_5XX_MIN
                && rate > rate0 * bar::VOTE_5XX_RATIO
                && rate - rate0 > bar::VOTE_5XX_POINTS;
            let _ = writeln!(
                out,
                "   4. {what} errors (Node's 5xx on {route}): {e5} of {n} ({}) against {e50} of {n0} ({}) a week earlier: {}",
                pct(Some(rate)),
                pct(Some(rate0)),
                if errors {
                    "above the rule"
                } else {
                    "within it"
                }
            );
            if errors {
                fired.push(format!("{what} errors"));
            }
            if bands.is_empty() {
                // 5. Latency, sustained: three spans in a row, each with at
                // least 20 requests in both weeks, whose p99 is more than
                // 20 % and more than 50 ms above the same span a week
                // earlier.
                let hours: Vec<(i64, bool)> = now
                    .iter()
                    .filter_map(|&(t, n, _, p99)| {
                        let &(_, n0, _, p0) = before.iter().find(|b| b.0 == t - WEEK)?;
                        let (p99, p0) = (p99?, p0?);
                        (n >= bar::VOTE_MIN_PER_HOUR && n0 >= bar::VOTE_MIN_PER_HOUR).then_some((
                            t,
                            p99 > p0 * bar::VOTE_P99_RATIO && p99 - p0 > bar::VOTE_P99_FLOOR_MS,
                        ))
                    })
                    .collect();
                let run = longest_run(&hours, step);
                if hours.is_empty() {
                    // Not one span holds enough requests in both weeks: the rule
                    // compared nothing, and "0 of 0" is not a rule that held.
                    let _ = writeln!(
                        out,
                        "   5. {what} p99 (Node's duration_ms): no {unit} holds {} requests in both weeks; the rule is not evaluated",
                        bar::VOTE_MIN_PER_HOUR
                    );
                    thin.push(format!("{what} p99"));
                } else {
                    let _ = writeln!(
                        out,
                        "   5. {what} p99 (Node's duration_ms): {} of {} comparable {unit}s more than 20 % and 50 ms above a week earlier, longest run {run}; stops at {} in a row",
                        hours.iter().filter(|h| h.1).count(),
                        hours.len(),
                        bar::SUSTAINED_HOURS
                    );
                }
                if run >= bar::SUSTAINED_HOURS {
                    fired.push(format!("{what} p99, sustained"));
                }
            } else {
                // 5. Vote latency, sustained, by volume: the same three
                // hours, each against the hours of the week before with as
                // many votes.
                latency_by_volume(out, &now, &before, bands, what, &mut fired, &mut thin);
            }
        }
        _ => missing.push(format!("Node's {what} lines")),
    }
    // Target 5xx over all routes: context only. They are non-zero on nearly
    // every day and swing by two orders of magnitude (15 to 1,999 a day),
    // deploys included, so they cannot attribute a stop to the shadow.
    if let (Some(now), Some(before)) = (series("target_5xx"), series("target_5xx_previous")) {
        let _ = writeln!(
            out,
            "   target 5xx, all routes (context, not a stop): {} in the window, {} the same span a week earlier",
            now.iter().map(|p| p.1).sum::<f64>(),
            before.iter().map(|p| p.1).sum::<f64>()
        );
    }
    for name in &missing {
        let _ = writeln!(out, "   {name}: no metric read");
    }
    missing.extend(thin);
    // Beside the verdict: how many copies were held above the hold's bound.
    let held = hold.as_ref().map_or(String::new(), |h| {
        format!(
            "; copies held above {} ms in the window {}",
            bar::STOP_MIRROR_P99_MS,
            h.over_text()
        )
    });
    add(
        "stop rule",
        if fired.is_empty() && missing.is_empty() {
            format!("never fired{held}")
        } else if fired.is_empty() {
            format!("not read: {}{held}", missing.join(", "))
        } else {
            format!("fired: {}{held}", fired.join(", "))
        },
        if !fired.is_empty() {
            Mark::Stop
        } else if !missing.is_empty() {
            Mark::NotEvaluated
        } else {
            Mark::Pass
        },
    );
}
