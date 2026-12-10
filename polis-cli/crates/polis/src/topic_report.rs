//! `polis topic report REPORT`: a report's topics with the numbers the topic
//! report page shows, so that a person or their agent can choose a topic.
//!
//! One read and nothing else: `GET /api/v3/delphi/topicReport?report_id=`,
//! the stored `polis-topic-report/1` document in the form a reader gets
//! (`polis_contracts::delphi_topic_report`, `polis_contracts::topic_report`).
//! Every number printed is a field the document carries, under the name the
//! page uses for it. Two are counted from fields it carries, as the page
//! counts them: a topic's `divided` (its comments on which one group clearly
//! agrees and another clearly disagrees, from each group's `side`) and a
//! comment's `stand`. A topic's `votes` is counted as the page counts it,
//! from the voters of the comments it still shows. Votes are the document's
//! named counts (`agree`, `disagree`, `pass`); nothing here reads or turns
//! a signed vote.
//!
//! When any comment of the capture is held back now, the route serves no
//! narrative or statement from it at all (it sends the document without its
//! texts, in the reader form). A text the rule gives a topic is then
//! `withheld`, never `chosen`: it may have been written.
//!
//! Sorting, keeping the first rows, choosing columns and choosing a level all
//! happen here, after the read, on the one document: they ask the site for
//! nothing more.
use crate::{profiles, public_client, public_id, str_arg};
use clap::ArgMatches;
use polis_contracts::delphi_topic_report::{Freshness, NoReport, Refused, Version, PATH};
use polis_contracts::topic_report::{self as doc, Comment, Report, Side, Topic};
use polis_contracts::{Error, Result};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Every column of the topic list, in the order `--columns all` prints them.
pub const TOPIC_COLUMNS: &[&str] = &[
    "place",
    "id",
    "level",
    "comments",
    "votes",
    "important",
    "importance",
    "consensus",
    "consensus_either_way",
    "divided",
    "included",
    "narrative",
    "statement",
    "also",
    "inside",
    "name",
];
/// What the topic list prints without `--columns`.
pub const TOPIC_DEFAULT: &[&str] = &[
    "place",
    "id",
    "comments",
    "importance",
    "consensus",
    "divided",
    "votes",
    "included",
    "narrative",
    "statement",
    "name",
];
/// Every column of one topic's comments (`--topic`).
pub const COMMENT_COLUMNS: &[&str] = &[
    "id",
    "agree",
    "disagree",
    "pass",
    "voters",
    "important",
    "importance",
    "consensus",
    "consensus_either_way",
    "inclusion",
    "stand",
    "distance",
    "included",
    "text",
];
/// What `--topic` prints without `--columns`.
pub const COMMENT_DEFAULT: &[&str] = &[
    "id",
    "agree",
    "disagree",
    "pass",
    "important",
    "consensus",
    "inclusion",
    "stand",
    "included",
    "text",
];
/// The `--sort` values. `place` is the report's own order.
pub const SORTS: &[&str] = &[
    "place",
    "importance",
    "consensus",
    "divided",
    "votes",
    "comments",
    "included",
];

/// The contract's own message for an unknown report, so that a change of its
/// wording cannot make every unknown report read as a site without the route.
fn not_found_message() -> String {
    Refused::UnknownReport(String::new()).body().message
}

fn newer() -> Error {
    Error::new(
        "topic_report_newer",
        "The site sent a newer form of the topic report than this polis reads.",
        "Run polis update, then read again. Nothing was written or generated.",
        1,
    )
}

/// A body the document's types refuse: a field they do not know means a newer
/// document; anything else is not a topic report.
fn refused(e: serde_json::Error) -> Error {
    if e.to_string().contains("unknown field") {
        newer()
    } else {
        invalid()
    }
}

fn invalid() -> Error {
    Error::new(
        "invalid_response",
        "The site returned something that is not a topic report.",
        "Check the report ID and the selected site; ask the operator to check API compatibility. Nothing was written or generated.",
        1,
    )
}

fn not_stored() -> Error {
    Error::new(
        "topic_report_not_stored",
        "No topic report is stored for this report's conversation.",
        "A topic report is made by the site's report jobs; this command starts nothing. Read again once one is stored.",
        1,
    )
}

/// What the command was asked for, checked before anything is read.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub sort: String,
    pub limit: Option<usize>,
    pub columns: Vec<String>,
    pub level: Option<u32>,
    pub topic: Option<String>,
}

fn topic_id_shape(id: &str) -> bool {
    match id.split_once('_') {
        Some((level, cluster)) => [level, cluster].iter().all(|part| {
            !part.is_empty()
                && part.len() <= 10
                && part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u32>().is_ok_and(|n| n.to_string() == *part)
        }),
        None => false,
    }
}

impl Options {
    /// The options as given; refused with exit 2 before any read.
    pub fn new(
        sort: &str,
        limit: Option<usize>,
        columns: Option<&str>,
        level: Option<u32>,
        topic: Option<&str>,
    ) -> Result<Self> {
        if !SORTS.contains(&sort) {
            return Err(Error::input(format!(
                "--sort must be one of {}.",
                SORTS.join(", ")
            )));
        }
        if let Some(id) = topic {
            if !topic_id_shape(id) {
                return Err(Error::input(
                    "--topic takes a topic ID such as 0_3 (level, underscore, cluster), as the list prints it.",
                ));
            }
            if sort == "comments" {
                return Err(Error::input(
                    "--sort comments orders topics; with --topic use place, importance, consensus, divided, votes or included.",
                ));
            }
        }
        let (all, default) = if topic.is_some() {
            (COMMENT_COLUMNS, COMMENT_DEFAULT)
        } else {
            (TOPIC_COLUMNS, TOPIC_DEFAULT)
        };
        let columns: Vec<String> = match columns.map(str::trim) {
            None => default.iter().map(|c| (*c).to_owned()).collect(),
            Some("all") => all.iter().map(|c| (*c).to_owned()).collect(),
            Some(list) => {
                let mut out: Vec<String> = Vec::new();
                for name in list.split(',').map(str::trim) {
                    if !all.contains(&name) {
                        return Err(Error::input(format!(
                            "Unknown column {name:?}. Columns{}: {} (or all).",
                            if topic.is_some() { " with --topic" } else { "" },
                            all.join(", ")
                        )));
                    }
                    if !out.iter().any(|c| c == name) {
                        out.push(name.to_owned());
                    }
                }
                out
            }
        };
        Ok(Self {
            sort: sort.to_owned(),
            limit,
            columns,
            level,
            topic: topic.map(str::to_owned),
        })
    }
}

/// The route's answer: the document, and what the route says of it.
#[derive(Debug, Clone)]
pub struct Read {
    pub report: Report,
    pub version: Option<String>,
    pub versions: Vec<Version>,
    pub freshness: Option<Freshness>,
}

/// The route's 200 body: a report (it has a `schema`), or the contract's
/// no-report answer, which is refused here as `topic_report_not_stored`.
pub fn parse(mut value: Value) -> Result<Read> {
    if value.get("schema").is_none() {
        if serde_json::from_value::<NoReport>(value).is_ok() {
            return Err(not_stored());
        }
        return Err(invalid());
    }
    match value.get("schema").and_then(Value::as_str) {
        Some(doc::SCHEMA) => {}
        Some(other) if other.starts_with("polis-topic-report/") => return Err(newer()),
        _ => return Err(invalid()),
    }
    let object = value.as_object_mut().ok_or_else(invalid)?;
    let version = match object.remove("version") {
        None | Some(Value::Null) => None,
        Some(Value::String(digest)) => Some(digest),
        Some(_) => return Err(invalid()),
    };
    let versions = match object.remove("versions") {
        None | Some(Value::Null) => Vec::new(),
        Some(list) => serde_json::from_value(list).map_err(refused)?,
    };
    let freshness = match object.remove("freshness") {
        None | Some(Value::Null) => None,
        Some(f) => Some(serde_json::from_value(f).map_err(refused)?),
    };
    let report: Report = serde_json::from_value(value).map_err(refused)?;
    if report.schema != doc::SCHEMA {
        return Err(invalid());
    }
    Ok(Read {
        report,
        version,
        versions,
        freshness,
    })
}

/// Where the groups stand on a comment together, from each one's side, as the
/// page reads it (`client-topic-report/src/report.js`, `stand`): `opposed`
/// when one group clearly agrees and another clearly disagrees.
pub fn stand(sides: &[Side]) -> &'static str {
    let agrees = |s: &Side| *s == Side::Agrees;
    let disagrees = |s: &Side| matches!(s, Side::Disagrees | Side::NobodyAgreed);
    if sides.is_empty() {
        "mixed"
    } else if sides.iter().all(agrees) {
        "agree"
    } else if sides.iter().all(disagrees) {
        "disagree"
    } else if sides.iter().any(agrees) && sides.iter().any(disagrees) {
        "opposed"
    } else if sides.contains(&Side::TooFewVotes) {
        "few"
    } else {
        "mixed"
    }
}

/// Whether a text is in the document (`written`); given to the topic by the
/// rule but not served because a comment of the capture is held back now, so
/// it may have been written (`withheld`); given by the rule and not written
/// (`chosen`); or not given by the rule (`none`).
fn text_state(written: bool, chosen: bool, withheld: bool) -> &'static str {
    if written {
        "written"
    } else if !chosen {
        "none"
    } else if withheld {
        "withheld"
    } else {
        "chosen"
    }
}

fn level_of(id: &str) -> Option<u32> {
    id.split_once('_').and_then(|(level, _)| level.parse().ok())
}

/// A topic as the list shows it: its place among the topics that still have
/// comments, in the report's order, how many of its comments divide, its
/// votes over the comments it still shows (as the page counts them), and
/// whether the route withheld the report's texts.
struct Row<'a> {
    place: usize,
    topic: &'a Topic,
    divided: usize,
    votes: u64,
    withheld: bool,
}

fn rows<'a>(report: &'a Report, by_id: &BTreeMap<i32, &'a Comment>) -> Vec<Row<'a>> {
    report
        .topics
        .iter()
        // A comment can be held back after the report was stored; a topic with
        // none left is not shown, as on the page.
        .filter(|t| !t.comments.is_empty())
        .enumerate()
        .map(|(i, topic)| Row {
            place: i + 1,
            topic,
            divided: topic
                .comments
                .iter()
                .filter_map(|id| by_id.get(id))
                .filter(|c| stand(&c.sides) == "opposed")
                .count(),
            votes: topic
                .comments
                .iter()
                .filter_map(|id| by_id.get(id))
                .map(|c| c.votes.voters())
                .sum(),
            // The route sends no text from a capture once any of its comments
            // is held back, and held_back counts exactly those comments.
            withheld: report.held_back > 0,
        })
        .collect()
}

fn topic_cell(row: &Row, column: &str) -> Value {
    let t = row.topic;
    match column {
        "place" => json!(row.place),
        "id" => json!(t.id),
        "level" => json!(t.level),
        "name" => json!(t.name),
        "comments" => json!(t.comments.len()),
        "votes" => json!(row.votes),
        "important" => json!(t.important),
        "importance" => json!(t.importance),
        "consensus" => json!(t.consensus),
        "consensus_either_way" => json!(t.consensus_either_way),
        "divided" => json!(row.divided),
        "included" => json!(t.included.len()),
        "narrative" => json!(text_state(
            t.narrative.is_some(),
            t.chosen.narrative,
            row.withheld
        )),
        "statement" => json!(text_state(
            t.statement.is_some(),
            t.chosen.statement,
            row.withheld
        )),
        "also" => json!(t.also.iter().map(|a| a.id.as_str()).collect::<Vec<_>>()),
        "inside" => json!(t.inside),
        _ => Value::Null,
    }
}

fn comment_cell(c: &Comment, column: &str, included: Option<usize>) -> Value {
    match column {
        "id" => json!(c.id),
        "text" => json!(c.text),
        "agree" => json!(c.votes.agree),
        "disagree" => json!(c.votes.disagree),
        "pass" => json!(c.votes.pass),
        "voters" => json!(c.votes.voters()),
        "important" => json!(c.important),
        "importance" => json!(c.importance),
        "consensus" => json!(c.consensus),
        "consensus_either_way" => json!(c.consensus_either_way),
        "inclusion" => serde_json::to_value(c.inclusion).unwrap_or(Value::Null),
        "stand" => json!(stand(&c.sides)),
        "distance" => json!(c.distance),
        "included" => json!(included),
        _ => Value::Null,
    }
}

/// Larger first, unknown last.
fn descending(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn topic_key(row: &Row, sort: &str) -> Option<f64> {
    let t = row.topic;
    match sort {
        "importance" => t.importance,
        "consensus" => t.consensus,
        // The page's "Most divided": the share of the topic's comments.
        "divided" => Some(row.divided as f64 / t.comments.len() as f64),
        "votes" => Some(row.votes as f64),
        "comments" => Some(t.comments.len() as f64),
        "included" => Some(t.included.len() as f64),
        _ => None,
    }
}

fn header(read: &Read, report_id: &str) -> Map<String, Value> {
    let r = &read.report;
    let mut out = Map::new();
    out.insert("report_id".into(), json!(report_id));
    out.insert("version".into(), json!(read.version));
    out.insert("read_at_ms".into(), json!(r.read_at_ms));
    out.insert(
        "freshness".into(),
        serde_json::to_value(&read.freshness).unwrap_or(Value::Null),
    );
    out.insert("versions".into(), json!(read.versions.len()));
    out.insert("run_job_id".into(), json!(r.run.job_id));
    out.insert("conversation_title".into(), json!(r.conversation.title));
    out.insert(
        "order".into(),
        serde_json::to_value(r.order).unwrap_or(Value::Null),
    );
    out.insert("groups".into(), json!(r.groups.len()));
    out.insert("held_back".into(), json!(r.held_back));
    out.insert("statement_most".into(), json!(r.rule.statement_most));
    out
}

/// The view the options ask for, from one read.
pub fn view(read: &Read, report_id: &str, options: &Options) -> Result<Value> {
    let report = &read.report;
    let by_id: BTreeMap<i32, &Comment> = report.comments.iter().map(|c| (c.id, c)).collect();
    let all = rows(report, &by_id);
    let mut out = header(read, report_id);
    out.insert("topics_total".into(), json!(all.len()));
    out.insert("sort".into(), json!(options.sort));
    out.insert("columns".into(), json!(options.columns));
    if let Some(id) = &options.topic {
        let row = all
            .iter()
            .find(|r| r.topic.id == *id || r.topic.also.iter().any(|a| a.id == *id))
            .ok_or_else(|| {
                Error::new(
                    "topic_not_found",
                    format!("This topic report has no topic {id} with comments shown."),
                    "Run polis topic report REPORT to list the topic IDs.",
                    2,
                )
            })?;
        let whole: Map<String, Value> = TOPIC_COLUMNS
            .iter()
            .map(|c| ((*c).to_owned(), topic_cell(row, c)))
            .collect();
        let included: BTreeMap<i32, usize> = row
            .topic
            .included
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i + 1))
            .collect();
        let mut comments: Vec<&Comment> = row
            .topic
            .comments
            .iter()
            .filter_map(|id| by_id.get(id).copied())
            .collect();
        let position = |c: &Comment| included.get(&c.id).map(|n| *n as f64);
        match options.sort.as_str() {
            "importance" => comments.sort_by(|a, b| descending(a.importance, b.importance)),
            "consensus" => comments.sort_by(|a, b| descending(a.consensus, b.consensus)),
            "votes" => comments.sort_by_key(|c| std::cmp::Reverse(c.votes.voters())),
            // The page's "Most divided": opposed first, then the distance.
            "divided" => comments.sort_by(|a, b| {
                (stand(&b.sides) == "opposed")
                    .cmp(&(stand(&a.sides) == "opposed"))
                    .then(descending(a.distance, b.distance))
            }),
            // The comments a statement would be written from first.
            "included" => comments.sort_by(|a, b| match (position(a), position(b)) {
                (Some(x), Some(y)) => x.total_cmp(&y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }),
            _ => {}
        }
        if let Some(limit) = options.limit {
            comments.truncate(limit);
        }
        let comments: Vec<Value> = comments
            .iter()
            .map(|c| {
                Value::Object(
                    options
                        .columns
                        .iter()
                        .map(|col| {
                            (
                                col.clone(),
                                comment_cell(c, col, included.get(&c.id).copied()),
                            )
                        })
                        .collect(),
                )
            })
            .collect();
        out.insert("topic".into(), Value::Object(whole));
        out.insert("comments".into(), Value::Array(comments));
        return Ok(Value::Object(out));
    }
    let mut chosen: Vec<&Row> = all
        .iter()
        .filter(|r| {
            options.level.is_none_or(|level| {
                r.topic.level == level
                    || r.topic.also.iter().any(|a| level_of(&a.id) == Some(level))
            })
        })
        .collect();
    if options.sort != "place" {
        // Stable: equal keys keep the report's order.
        chosen.sort_by(|a, b| descending(topic_key(a, &options.sort), topic_key(b, &options.sort)));
    }
    if let Some(limit) = options.limit {
        chosen.truncate(limit);
    }
    out.insert("level".into(), json!(options.level));
    let topics: Vec<Value> = chosen
        .iter()
        .map(|row| {
            Value::Object(
                options
                    .columns
                    .iter()
                    .map(|col| (col.clone(), topic_cell(row, col)))
                    .collect(),
            )
        })
        .collect();
    out.insert("topics".into(), Value::Array(topics));
    Ok(Value::Object(out))
}

fn read_error(mut e: Error) -> Error {
    match e.upstream["status"].as_u64() {
        // The contract's own 404 names the report it could not find.
        Some(404) if e.upstream["message"] == not_found_message() => {
            e.code = "report_not_found";
            e.message = "The site has no report with this ID.".into();
            e.action =
                "Check the report ID and the selected site. Nothing was written or generated.";
            e.exit = 1;
        }
        // Any other 404 is a site that does not serve this read.
        Some(404) => {
            e.code = "capability_unavailable";
            e.message = "This site does not serve the topic report read.".into();
            e.action =
                "Ask the operator whether the topic report route is on; no topics were invented.";
            e.exit = 8;
        }
        Some(503) => {
            e.code = "topic_report_busy";
            e.message = "The topic report read is busy and shed this request.".into();
            e.action = "Ask again after a second or more; asking again is safe. No automatic retry was made.";
            e.exit = 6;
        }
        Some(422) => {
            e.code = "topic_report_too_large";
            e.message = "This topic report is larger than the site sends.".into();
            e.action = "Read the report on its page; the route never sends part of one.";
            e.exit = 1;
        }
        _ => {}
    }
    e
}

pub fn execute(
    m: &ArgMatches,
    config: &profiles::Config,
    site: &str,
    timeout: u64,
) -> Result<Value> {
    let report_id = str_arg(m, "report");
    // Before any credential or request.
    public_id(report_id).map_err(|_| Error::input("Use an alphanumeric public report ID."))?;
    let options = Options::new(
        str_arg(m, "sort"),
        m.get_one::<u32>("limit").map(|n| *n as usize),
        m.get_one::<String>("columns").map(String::as_str),
        m.get_one::<u32>("level").copied(),
        m.get_one::<String>("topic").map(String::as_str),
    )?;
    let c = public_client(config, site, timeout)?;
    let value = c
        .request(
            "GET",
            PATH,
            &[("report_id".into(), report_id.into())],
            None,
            false,
        )
        .map_err(read_error)?;
    view(&parse(value)?, report_id, &options)
}

fn number(v: &Value, digits: usize) -> String {
    v.as_f64()
        .map_or_else(|| "-".into(), |n| format!("{n:.digits$}"))
}

fn percent(v: &Value) -> String {
    v.as_f64()
        .map_or_else(|| "-".into(), |n| format!("{:.1}%", 100.0 * n))
}

fn short(text: &str, most: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(most).collect();
    if flat.chars().count() > most {
        out.push('…');
    }
    out
}

/// A cell as the table prints it.
fn cell(column: &str, v: &Value) -> String {
    match column {
        "importance" => percent(v),
        "consensus" | "consensus_either_way" | "distance" => number(v, 2),
        "name" => short(v.as_str().unwrap_or(""), 60),
        "text" => short(v.as_str().unwrap_or(""), 72),
        "also" => {
            let ids: Vec<&str> = v
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if ids.is_empty() {
                "-".into()
            } else {
                ids.join(",")
            }
        }
        _ => match v {
            Value::Null => "-".into(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        },
    }
}

fn table(columns: &[String], rows: &[Value]) -> String {
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|row| columns.iter().map(|c| cell(c, &row[c.as_str()])).collect())
        .collect();
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            cells
                .iter()
                .map(|r| r[i].chars().count())
                .chain([c.chars().count()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |parts: Vec<String>| {
        let last = parts.len().saturating_sub(1);
        let mut s = String::new();
        for (i, part) in parts.into_iter().enumerate() {
            if i > 0 {
                s.push_str("  ");
            }
            let pad = widths[i].saturating_sub(part.chars().count());
            s.push_str(&part);
            if i < last {
                s.push_str(&" ".repeat(pad));
            }
        }
        s.push('\n');
        s
    };
    let mut out = line(columns.iter().map(|c| c.to_uppercase()).collect());
    for row in cells {
        out.push_str(&line(row));
    }
    out
}

fn iso(v: &Value) -> String {
    v.as_u64()
        .map_or_else(|| "-".into(), |ms| crate::delphi_access::iso_utc(ms as i64))
}

/// The first line: which report and capture, when it was captured, and how
/// the site judged its freshness when it was read.
fn first_line(v: &Value) -> String {
    let version = v["version"]
        .as_str()
        .map_or_else(|| "-".to_owned(), |d| d.chars().take(12).collect());
    let f = &v["freshness"];
    let fresh = match f["status"].as_str() {
        Some(status @ ("fresh" | "stale")) => format!(
            "{status} at {}: {} new votes, {} new comments since",
            iso(&f["checked_at_ms"]),
            f["new_votes"],
            f["new_comments"]
        ),
        Some("unknown") => format!(
            "freshness unknown at {} ({})",
            iso(&f["checked_at_ms"]),
            f["reason"].as_str().unwrap_or("-")
        ),
        _ => "freshness not given".into(),
    };
    format!(
        "Topic report {}, capture {version}, captured {}; {fresh}\n",
        v["report_id"].as_str().unwrap_or("-"),
        iso(&v["read_at_ms"]),
    )
}

/// The terminal view.
pub fn text(v: &Value) -> String {
    let mut out = first_line(v);
    let order = match v["order"].as_str() {
        Some("importance") => "by importance (share of votes that said important)",
        Some("consensus") => "by group-informed consensus either way (no vote said important)",
        _ => "in the report's order",
    };
    let columns: Vec<String> = v["columns"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let held = v["held_back"].as_u64().unwrap_or(0);
    let held = if held > 0 {
        format!("; {held} comments held back since the capture")
    } else {
        String::new()
    };
    if let Some(topic) = v.get("topic") {
        out.push_str(&format!(
            "Topic {} {:?} (place {} of {}, level {}): {} comments, {} votes, importance {}, consensus {}, divided {}, {} with enough consensus to include; narrative {}, statement {}{held}\n",
            cell("id", &topic["id"]),
            topic["name"].as_str().unwrap_or(""),
            topic["place"],
            v["topics_total"],
            topic["level"],
            topic["comments"],
            topic["votes"],
            percent(&topic["importance"]),
            number(&topic["consensus"], 2),
            topic["divided"],
            topic["included"],
            cell("narrative", &topic["narrative"]),
            cell("statement", &topic["statement"]),
        ));
        out.push_str(&format!(
            "Also named: {}; inside: {}. A statement is written from the first {} included.\n",
            cell("also", &topic["also"]),
            cell("inside", &topic["inside"]),
            v["statement_most"],
        ));
        let rows = v["comments"].as_array().cloned().unwrap_or_default();
        out.push_str(&table(&columns, &rows));
        return out;
    }
    let rows = v["topics"].as_array().cloned().unwrap_or_default();
    let level = v["level"]
        .as_u64()
        .map_or_else(String::new, |l| format!(", level {l}"));
    out.push_str(&format!(
        "{} topics, {order}; {} groups; showing {}{level}, sorted by {}{held}\n",
        v["topics_total"],
        v["groups"],
        rows.len(),
        v["sort"].as_str().unwrap_or("place"),
    ));
    out.push_str(&table(&columns, &rows));
    out
}

#[cfg(test)]
#[path = "topic_report_fixture.rs"]
pub(crate) mod fixture;

#[cfg(test)]
mod tests {
    use super::*;

    fn read() -> Read {
        parse(fixture::route_body()).unwrap()
    }

    fn options(
        sort: &str,
        limit: Option<usize>,
        columns: Option<&str>,
        level: Option<u32>,
        topic: Option<&str>,
    ) -> Options {
        Options::new(sort, limit, columns, level, topic).unwrap()
    }

    fn ids(v: &Value) -> Vec<String> {
        v["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn the_fixture_is_a_whole_document_and_parses() {
        let read = read();
        read.report.check().unwrap();
        assert_eq!(read.versions.len(), 1);
        assert!(matches!(
            read.freshness,
            Some(Freshness::Stale { new_votes: 12, .. })
        ));
        // The coarse topic with the fountain's one comment is the fine one.
        let fountain = read.report.topics.iter().find(|t| t.id == "0_2").unwrap();
        assert_eq!(fountain.also[0].id, "1_1");
    }

    #[test]
    fn the_default_list_keeps_the_reports_order_and_its_numbers() {
        let read = read();
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("place", None, None, None, None),
        )
        .unwrap();
        let expected: Vec<String> = read.report.topics.iter().map(|t| t.id.clone()).collect();
        assert_eq!(ids(&v), expected);
        assert_eq!(v["topics_total"], 5);
        assert_eq!(v["order"], "importance");
        for (row, topic) in v["topics"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&read.report.topics)
        {
            assert_eq!(row["importance"], json!(topic.importance));
            assert_eq!(row["consensus"], json!(topic.consensus));
            assert_eq!(row["votes"], json!(topic.votes));
            assert_eq!(row["included"], json!(topic.included.len()));
            assert_eq!(row.as_object().unwrap().len(), TOPIC_DEFAULT.len());
        }
        // Places count from one, in the report's order.
        let places: Vec<u64> = v["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["place"].as_u64().unwrap())
            .collect();
        assert_eq!(places, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn divided_counts_the_comments_on_which_groups_stand_opposed() {
        let v = view(
            &read(),
            "r0examplereportid0000",
            &options("divided", None, Some("id,divided,comments"), None, None),
        )
        .unwrap();
        // Only "Close the main road to cars" has one group agreeing and the other disagreeing.
        let first = &v["topics"][0];
        assert_eq!(first["divided"], 1);
        assert!(["0_1", "1_0"].contains(&first["id"].as_str().unwrap()));
        // 0_1 holds it in two comments (a half), 1_0 in five.
        assert_eq!(first["id"], "0_1");
        assert_eq!(v["topics"][1]["id"], "1_0");
        let rest: Vec<u64> = v["topics"].as_array().unwrap()[2..]
            .iter()
            .map(|t| t["divided"].as_u64().unwrap())
            .collect();
        assert_eq!(rest, vec![0, 0, 0]);
    }

    #[test]
    fn sorting_descends_with_unknowns_last_and_keeps_the_top_n() {
        let read = read();
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("consensus", Some(2), Some("id,consensus"), None, None),
        )
        .unwrap();
        let rows = v["topics"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let mut all: Vec<(String, f64)> = read
            .report
            .topics
            .iter()
            .map(|t| (t.id.clone(), t.consensus.unwrap()))
            .collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1));
        assert_eq!(rows[0]["id"], all[0].0.as_str());
        assert_eq!(rows[1]["id"], all[1].0.as_str());
        assert_eq!(rows[0].as_object().unwrap().len(), 2);
        assert!(descending(None, Some(0.1)) == Ordering::Greater);
        assert!(descending(Some(0.1), None) == Ordering::Less);
    }

    #[test]
    fn a_level_keeps_its_own_topics_and_those_merged_into_a_finer_one() {
        let v = view(
            &read(),
            "r0examplereportid0000",
            &options("place", None, Some("id,level,also"), Some(1), None),
        )
        .unwrap();
        let mut got = ids(&v);
        got.sort();
        // 1_0 is its own; 1_1 has the same comments as 0_2 and is listed under it.
        assert_eq!(got, vec!["0_2", "1_0"]);
        let v = view(
            &read(),
            "r0examplereportid0000",
            &options("place", None, None, Some(7), None),
        )
        .unwrap();
        assert!(v["topics"].as_array().unwrap().is_empty());
    }

    #[test]
    fn texts_are_written_chosen_or_none() {
        let v = view(
            &read(),
            "r0examplereportid0000",
            &options("place", None, Some("id,narrative,statement"), None, None),
        )
        .unwrap();
        let got: Vec<(&str, &str, &str)> = v["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["id"].as_str().unwrap(),
                    t["narrative"].as_str().unwrap(),
                    t["statement"].as_str().unwrap(),
                )
            })
            .collect();
        // Nothing is held back: Public spaces has both texts, two topics are
        // given a narrative that is not written, and two are given none.
        assert_eq!(
            got,
            vec![
                ("0_1", "chosen", "none"),
                ("1_0", "written", "written"),
                ("0_3", "chosen", "none"),
                ("0_0", "none", "none"),
                ("0_2", "none", "none"),
            ]
        );
    }

    #[test]
    fn texts_are_withheld_not_chosen_when_a_comment_is_held_back() {
        let stored = read();
        // The route's answer with comment 1 held back: the document without its
        // texts, in the contract's reader form.
        let served = parse(fixture::served_body(&[1])).unwrap();
        assert_eq!(served.report.held_back, 1);
        let v = view(
            &served,
            "r0examplereportid0000",
            &options(
                "place",
                None,
                Some("id,votes,narrative,statement"),
                None,
                None,
            ),
        )
        .unwrap();
        let rows = v["topics"].as_array().unwrap();
        let got: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|t| {
                (
                    t["id"].as_str().unwrap(),
                    t["narrative"].as_str().unwrap(),
                    t["statement"].as_str().unwrap(),
                )
            })
            .collect();
        // Public spaces' texts were written and are not served now; a text
        // the rule gives is withheld, never chosen; none stays none.
        assert_eq!(
            got,
            vec![
                ("0_1", "withheld", "none"),
                ("1_0", "withheld", "withheld"),
                ("0_3", "withheld", "none"),
                ("0_0", "none", "none"),
                ("0_2", "none", "none"),
            ]
        );
        // A topic's votes are its shown comments' voters, as the page counts
        // them; the stored total still counts the held-back comment.
        for row in rows {
            let topic = served
                .report
                .topics
                .iter()
                .find(|t| t.id == row["id"].as_str().unwrap())
                .unwrap();
            let shown: u64 = topic
                .comments
                .iter()
                .map(|id| {
                    served
                        .report
                        .comments
                        .iter()
                        .find(|c| c.id == *id)
                        .unwrap()
                        .votes
                        .voters()
                })
                .sum();
            assert_eq!(row["votes"], shown, "{row}");
        }
        let stored_votes = |r: &Read| {
            r.report
                .topics
                .iter()
                .find(|t| t.id == "0_1")
                .unwrap()
                .votes
        };
        assert_eq!(stored_votes(&served), stored_votes(&stored));
        let roads = rows.iter().find(|t| t["id"] == "0_1").unwrap();
        assert!(roads["votes"].as_u64().unwrap() < stored_votes(&stored));
        // Sorting by votes sorts by the shown number.
        let v = view(
            &served,
            "r0examplereportid0000",
            &options("votes", Some(1), Some("id,votes"), None, None),
        )
        .unwrap();
        assert_eq!(v["topics"][0]["id"], "1_0");
        assert_eq!(v["topics"][0]["votes"], 77 - 16);
        // The header says how many were held back.
        let full = view(
            &served,
            "r0examplereportid0000",
            &options("place", None, None, None, None),
        )
        .unwrap();
        let out = text(&full);
        assert!(
            out.lines()
                .nth(1)
                .unwrap()
                .ends_with("; 1 comments held back since the capture"),
            "{out}"
        );
        assert!(!out.contains("chosen"), "{out}");
    }

    #[test]
    fn ties_keep_the_reports_order() {
        let read = read();
        // 0_1 (a half) and 1_0 (a fifth) divide; the other three tie at none
        // and keep the report's order, which is not their id order.
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("divided", None, Some("id,divided"), None, None),
        )
        .unwrap();
        assert_eq!(ids(&v), vec!["0_1", "1_0", "0_3", "0_0", "0_2"]);
        // In one topic, comments 3 and 4 have 15 voters each and keep the
        // topic's order.
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("votes", None, Some("id,voters"), None, Some("1_0")),
        )
        .unwrap();
        let got: Vec<(i64, u64)> = v["comments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["id"].as_i64().unwrap(), c["voters"].as_u64().unwrap()))
            .collect();
        assert_eq!(got, vec![(0, 18), (1, 16), (3, 15), (4, 15), (2, 13)]);
    }

    #[test]
    fn the_first_line_reads_fresh_unknown_and_absent_freshness() {
        use polis_contracts::delphi_topic_report::UnknownReason;
        let mut read = read();
        let first = |read: &Read| {
            text(
                &view(
                    read,
                    "r0examplereportid0000",
                    &options("place", None, None, None, None),
                )
                .unwrap(),
            )
            .lines()
            .next()
            .unwrap()
            .to_owned()
        };
        read.freshness = Some(Freshness::Fresh {
            captured_at_ms: fixture::READ_AT,
            checked_at_ms: fixture::READ_AT + 60_000,
            new_votes: 0,
            new_comments: 0,
        });
        let line = first(&read);
        assert!(
            line.ends_with(
                "captured 2025-12-05T20:54:00Z; fresh at 2025-12-05T20:55:00Z: 0 new votes, 0 new comments since"
            ),
            "{line}"
        );
        read.freshness = Some(Freshness::Unknown {
            captured_at_ms: fixture::READ_AT,
            checked_at_ms: fixture::READ_AT + 60_000,
            reason: UnknownReason::ObservationUnavailable,
        });
        let line = first(&read);
        assert!(
            line.ends_with("freshness unknown at 2025-12-05T20:55:00Z (observation_unavailable)"),
            "{line}"
        );
        read.freshness = None;
        let line = first(&read);
        assert!(line.ends_with("; freshness not given"), "{line}");
    }

    #[test]
    fn one_topic_shows_its_comments_with_their_named_counts() {
        let read = read();
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("place", None, None, None, Some("1_0")),
        )
        .unwrap();
        assert_eq!(v["topic"]["id"], "1_0");
        let comments = v["comments"].as_array().unwrap();
        let got: Vec<i64> = comments.iter().map(|c| c["id"].as_i64().unwrap()).collect();
        assert_eq!(got, vec![0, 1, 2, 3, 4]);
        let road = &comments[1];
        assert_eq!(road["agree"], 9);
        assert_eq!(road["disagree"], 7);
        assert_eq!(road["pass"], 0);
        assert_eq!(road["important"], 9);
        assert_eq!(road["inclusion"], "not_enough");
        assert_eq!(road["stand"], "opposed");
        assert_eq!(road["included"], Value::Null);
        assert_eq!(comments[3]["inclusion"], "disagree");
        assert_eq!(comments[3]["stand"], "disagree");
        // Included comments carry their place in the topic's included list.
        let topic = read.report.topics.iter().find(|t| t.id == "1_0").unwrap();
        for (i, id) in topic.included.iter().enumerate() {
            let row = comments.iter().find(|c| c["id"] == *id).unwrap();
            assert_eq!(row["included"], i + 1);
        }
        // A merged name finds its topic.
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("place", None, None, None, Some("1_1")),
        )
        .unwrap();
        assert_eq!(v["topic"]["id"], "0_2");
        let e = view(
            &read,
            "r0examplereportid0000",
            &options("place", None, None, None, Some("9_9")),
        )
        .unwrap_err();
        assert_eq!((e.code, e.exit), ("topic_not_found", 2));
    }

    #[test]
    fn one_topic_sorts_by_inclusion_and_division() {
        let read = read();
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("included", Some(3), Some("id,included"), None, Some("1_0")),
        )
        .unwrap();
        let topic = read.report.topics.iter().find(|t| t.id == "1_0").unwrap();
        let got: Vec<i64> = v["comments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_i64().unwrap())
            .collect();
        let want: Vec<i64> = topic
            .included
            .iter()
            .take(3)
            .map(|n| i64::from(*n))
            .collect();
        assert_eq!(got, want);
        let v = view(
            &read,
            "r0examplereportid0000",
            &options("divided", Some(1), Some("id,stand"), None, Some("1_0")),
        )
        .unwrap();
        assert_eq!(v["comments"][0]["id"], 1);
    }

    #[test]
    fn options_are_refused_before_any_read() {
        for (sort, columns, topic) in [
            ("loudest", None, None),
            ("place", Some("id,density"), None),
            ("place", Some("text"), None),
            ("place", Some("name"), Some("0_1")),
            ("comments", None, Some("0_1")),
            ("place", None, Some("0-1")),
            ("place", None, Some("01_1")),
            ("place", None, Some("_1")),
        ] {
            let e = Options::new(sort, None, columns, None, topic).unwrap_err();
            assert_eq!(e.exit, 2, "{sort} {columns:?} {topic:?}");
        }
        assert_eq!(
            Options::new("place", None, Some("all"), None, None)
                .unwrap()
                .columns
                .len(),
            TOPIC_COLUMNS.len()
        );
        assert_eq!(
            Options::new("place", None, Some("name, id,name"), None, None)
                .unwrap()
                .columns,
            vec!["name", "id"]
        );
    }

    #[test]
    fn the_no_report_answer_and_other_bodies_are_refused() {
        let none = serde_json::to_value(NoReport::new("r0examplereportid0001".into())).unwrap();
        assert_eq!(parse(none).unwrap_err().code, "topic_report_not_stored");
        assert_eq!(
            parse(json!({"status":"success"})).unwrap_err().code,
            "invalid_response"
        );
        // A newer document: another version of the schema, or a field this
        // polis does not know, at the top or inside.
        let mut other = fixture::route_body();
        other["schema"] = json!("polis-topic-report/2");
        assert_eq!(parse(other).unwrap_err().code, "topic_report_newer");
        let mut extra = fixture::route_body();
        extra["unexpected"] = json!(1);
        assert_eq!(parse(extra).unwrap_err().code, "topic_report_newer");
        let mut inner = fixture::route_body();
        inner["topics"][0]["unexpected"] = json!(1);
        assert_eq!(parse(inner).unwrap_err().code, "topic_report_newer");
        // Not a topic report at all.
        let mut foreign = fixture::route_body();
        foreign["schema"] = json!("something-else/1");
        assert_eq!(parse(foreign).unwrap_err().code, "invalid_response");
        let mut broken = fixture::route_body();
        broken["topics"] = json!("x");
        assert_eq!(parse(broken).unwrap_err().code, "invalid_response");
        let e = newer();
        assert_eq!(e.exit, 1);
        assert!(e.action.contains("polis update"));
    }

    #[test]
    fn the_route_errors_are_named() {
        let error = |status: u16, message: Option<&str>| {
            let mut e = Error::new("operation_failed", "x", "y", 1);
            e.upstream = json!({"status": status});
            if let Some(m) = message {
                e.upstream["message"] = json!(m);
            }
            read_error(e)
        };
        // The contract's own refusal of an unknown report, word for word.
        let e = error(404, Some(&not_found_message()));
        assert_eq!((e.code, e.exit), ("report_not_found", 1));
        let e = error(404, None);
        assert_eq!((e.code, e.exit), ("capability_unavailable", 8));
        let e = error(503, Some("polis_err_topic_report_busy"));
        assert_eq!((e.code, e.exit), ("topic_report_busy", 6));
        let e = error(422, None);
        assert_eq!((e.code, e.exit), ("topic_report_too_large", 1));
        let e = error(500, None);
        assert_eq!((e.code, e.exit), ("operation_failed", 1));
    }

    #[test]
    fn the_table_has_a_header_line_and_one_line_per_topic() {
        let v = view(
            &read(),
            "r0examplereportid0000",
            &options("place", None, None, None, None),
        )
        .unwrap();
        let out = text(&v);
        let lines: Vec<&str> = out.lines().collect();
        assert!(
            lines[0].starts_with("Topic report r0examplereportid0000, capture "),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("captured 2025-12-05T20:54:00Z"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("stale at 2025-12-06T20:54:00Z: 12 new votes, 0 new comments since"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("5 topics, by importance"),
            "{}",
            lines[1]
        );
        assert!(lines[2].starts_with("PLACE  ID "), "{}", lines[2]);
        assert!(lines[2].ends_with("NAME"));
        assert_eq!(lines.len(), 3 + 5);
        // Importance as a percentage, consensus to two places.
        assert!(lines[3].contains('%'), "{}", lines[3]);
        let one = text(
            &view(
                &read(),
                "r0examplereportid0000",
                &options("place", None, None, None, Some("1_0")),
            )
            .unwrap(),
        );
        let lines: Vec<&str> = one.lines().collect();
        assert!(
            lines[1].starts_with("Topic 1_0 \"Public spaces\""),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].contains("A statement is written from the first 10 included."),
            "{}",
            lines[2]
        );
        assert_eq!(
            lines[3].split_whitespace().collect::<Vec<_>>().join(" "),
            "ID AGREE DISAGREE PASS IMPORTANT CONSENSUS INCLUSION STAND INCLUDED TEXT"
        );
        assert_eq!(lines.len(), 4 + 5);
    }
}
