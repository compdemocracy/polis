//! The daily run's two outputs, for a timer: the report written to a file
//! named by the window's end date and the route, and one summary line
//! appended to a log. Neither is needed for anything to be correct; both may
//! be deleted at any time. The summary line carries the verdict word, the
//! exit status and the criteria that are read first, each a count or a share
//! as the report prints it, never anything from a request.
use crate::report::{Criterion, Mark, Report, Verdict};
use crate::time;
use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Where `run` writes, besides standard output.
#[derive(Debug, Default, PartialEq)]
pub struct Outputs {
    /// `--report-dir`: the report goes to `<dir>/<window end date>-<route>.txt`
    /// instead of standard output.
    pub report_dir: Option<PathBuf>,
    /// `--summary-log`: one line is appended for the run.
    pub summary_log: Option<PathBuf>,
}

/// The criteria every summary line carries when the report has them: for
/// votes, status agreement, node_vote and the admitted share; for comments,
/// the admitted share, would serve, the stored comment and the author's vote.
/// Any other criterion that reads STOP or MISS is carried too.
pub const SUMMARY_CRITERIA: [&str; 6] = [
    "status agreement",
    "node_vote",
    "admitted share",
    "would serve",
    "stored comment",
    "author's vote",
];

/// The summary's verdict word; `None` is a run that ended in an error.
pub fn word(verdict: Option<Verdict>) -> &'static str {
    match verdict {
        Some(Verdict::Pass) => "OK",
        Some(Verdict::Examine) => "EXAMINE",
        Some(Verdict::TooLittle) => "TOO-LITTLE",
        Some(Verdict::Stop) => "STOP",
        None => "ERROR",
    }
}

/// `<dir>/<window end date>-<route>.txt`. The end is excluded from the
/// window, so a run of `--last-days 7` at 00:20Z on 2 December is named
/// 2026-12-02: the day it ran.
pub fn report_path(dir: &Path, window_to_s: i64, route: &str) -> PathBuf {
    dir.join(format!("{}-{route}.txt", &time::format(window_to_s)[..10]))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One line: when the run ended, the route, the verdict word, the exit
/// status, the window, then the summary criteria (`name: mark, value`)
/// separated by ` | `, or a note when there is no report.
pub fn summary_line(
    now_s: i64,
    route: &str,
    window: (i64, i64),
    verdict: Option<Verdict>,
    exit: i32,
    criteria: &[Criterion],
    note: Option<&str>,
) -> String {
    let mut line = format!(
        "{} {route} {} exit={exit} window={}..{}",
        time::format(now_s),
        word(verdict),
        time::format(window.0),
        time::format(window.1)
    );
    let carried = criteria.iter().filter(|c| {
        SUMMARY_CRITERIA.contains(&c.name) || matches!(c.mark, Mark::Stop | Mark::Miss)
    });
    for c in carried {
        line.push_str(&format!(
            " | {}: {}, {}",
            c.name,
            c.mark.text(),
            one_line(&c.value)
        ));
    }
    if let Some(note) = note {
        line.push_str(&format!(" | {}", one_line(note)));
    }
    line
}

/// Written beside the file and renamed over it, so a reader never sees half
/// a report.
fn write_whole(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let partial = path.with_extension("txt.partial");
    std::fs::write(&partial, text)
        .with_context(|| format!("cannot write {}", partial.display()))?;
    std::fs::rename(&partial, path)
        .with_context(|| format!("cannot rename {} to {}", partial.display(), path.display()))
}

fn append(path: &Path, line: &str) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.write_all(format!("{line}\n").as_bytes())
        .with_context(|| format!("cannot append to {}", path.display()))
}

/// After `run`: the report to its file (or standard output), the error to
/// standard error, the summary line to its log. Returns the exit status:
/// the verdict's, or 3 when the run or the report's file failed. Without
/// either option it behaves as `run` always has.
pub fn finish(
    route: &str,
    window: (i64, i64),
    outputs: &Outputs,
    now_s: i64,
    outcome: Result<Report>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<i32> {
    if outputs.report_dir.is_none() && outputs.summary_log.is_none() {
        let report = outcome?;
        write!(stdout, "{}", report.text)?;
        return Ok(report.verdict.exit_code());
    }
    let (report, error) = match outcome {
        Ok(report) => (Some(report), None),
        Err(e) => (None, Some(format!("polis-shadow: {e:#}\n"))),
    };
    if let Some(error) = &error {
        write!(stderr, "{error}")?;
    }
    let text = match (&report, &error) {
        (Some(report), _) => report.text.clone(),
        (None, Some(error)) => error.clone(),
        (None, None) => String::new(),
    };
    let mut verdict = report.as_ref().map(|r| r.verdict);
    let mut note = error
        .as_ref()
        .map(|_| "the run failed: see the report's file or standard error".to_owned());
    match &outputs.report_dir {
        Some(dir) => {
            let path = report_path(dir, window.1, route);
            match write_whole(&path, &text) {
                Ok(()) => {
                    let _ = writeln!(stderr, "report: {}", path.display());
                }
                Err(e) => {
                    let _ = writeln!(stderr, "polis-shadow: {e:#}");
                    verdict = None;
                    note = Some("the report could not be written".to_owned());
                }
            }
        }
        None if report.is_some() => write!(stdout, "{text}")?,
        None => {}
    }
    let exit = verdict.map_or(3, Verdict::exit_code);
    if let Some(log) = &outputs.summary_log {
        let criteria = report.as_ref().map_or(&[][..], |r| &r.criteria[..]);
        let line = summary_line(
            now_s,
            route,
            window,
            verdict,
            exit,
            criteria,
            note.as_deref(),
        );
        append(log, &line)?;
    }
    Ok(exit)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{Command, parse_args_at};

    fn at(s: &str) -> i64 {
        time::parse(s).unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("polis-shadow-daily-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn report(verdict: Verdict, criteria: Vec<Criterion>) -> Report {
        Report {
            text: "polis-shadow: the report\nVERDICT: x\n".into(),
            criteria,
            verdict,
        }
    }

    fn criterion(name: &'static str, mark: Mark, value: &str) -> Criterion {
        Criterion {
            name,
            value: value.into(),
            mark,
        }
    }

    const WEEK: (&str, &str) = ("2026-11-25T00:00:00Z", "2026-12-02T00:00:00Z");

    fn week() -> (i64, i64) {
        (at(WEEK.0), at(WEEK.1))
    }

    #[test]
    fn the_report_is_named_by_the_window_end_date_and_the_route() {
        assert_eq!(
            report_path(Path::new("/r"), at("2026-12-02T00:00:00Z"), "votes"),
            PathBuf::from("/r/2026-12-02-votes.txt")
        );
        assert_eq!(
            report_path(Path::new("/r"), at("2026-12-31T23:59:59Z"), "comments"),
            PathBuf::from("/r/2026-12-31-comments.txt")
        );
    }

    #[test]
    fn each_verdict_has_its_word() {
        assert_eq!(word(Some(Verdict::Pass)), "OK");
        assert_eq!(word(Some(Verdict::Examine)), "EXAMINE");
        assert_eq!(word(Some(Verdict::TooLittle)), "TOO-LITTLE");
        assert_eq!(word(Some(Verdict::Stop)), "STOP");
        assert_eq!(word(None), "ERROR");
    }

    #[test]
    fn the_summary_carries_the_criteria_read_first_and_any_stop_or_miss() {
        let criteria = vec![
            criterion("coverage", Mark::Pass, "not carried"),
            criterion(
                "status agreement",
                Mark::Pass,
                "99.98 % (6002 / 6003);\n disagree 0",
            ),
            criterion("node_vote", Mark::Miss, "different 0"),
            criterion("writer latency", Mark::Stop, "p99 90 ms"),
            criterion("admitted share", Mark::Info, "99.93 % (6003 of 6007)"),
        ];
        let line = summary_line(
            at("2026-12-02T00:21:07Z"),
            "votes",
            week(),
            Some(Verdict::Stop),
            1,
            &criteria,
            None,
        );
        assert_eq!(
            line,
            "2026-12-02T00:21:07Z votes STOP exit=1 window=2026-11-25T00:00:00Z..2026-12-02T00:00:00Z \
             | status agreement: pass, 99.98 % (6002 / 6003); disagree 0 \
             | node_vote: MISS, different 0 \
             | writer latency: STOP, p99 90 ms \
             | admitted share: reported, 99.93 % (6003 of 6007)"
        );
        assert!(!line.contains('\n'));
    }

    #[test]
    fn a_daily_run_writes_its_report_and_appends_one_line_per_run() {
        let dir = scratch("ok");
        let outputs = Outputs {
            report_dir: Some(dir.join("shadow")),
            summary_log: Some(dir.join("shadow-daily.log")),
        };
        let (mut out, mut err) = (vec![], vec![]);
        let now = at("2026-12-02T00:21:07Z");
        let criteria = vec![criterion("would serve", Mark::Pass, "100.00 % of 40")];
        let code = finish(
            "comments",
            week(),
            &outputs,
            now,
            Ok(report(Verdict::TooLittle, criteria)),
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(code, 2);
        assert!(
            out.is_empty(),
            "the report goes to its file, not standard output"
        );
        let path = dir.join("shadow/2026-12-02-comments.txt");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "polis-shadow: the report\nVERDICT: x\n"
        );
        assert!(!dir.join("shadow/2026-12-02-comments.txt.partial").exists());
        let code = finish(
            "votes",
            week(),
            &outputs,
            now,
            Ok(report(Verdict::Pass, vec![])),
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(code, 0);
        let log = std::fs::read_to_string(dir.join("shadow-daily.log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("2026-12-02T00:21:07Z comments TOO-LITTLE exit=2 "),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].ends_with(" | would serve: pass, 100.00 % of 40"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("2026-12-02T00:21:07Z votes OK exit=0 "),
            "{}",
            lines[1]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_run_is_logged_as_an_error_with_exit_3() {
        let dir = scratch("error");
        let outputs = Outputs {
            report_dir: Some(dir.clone()),
            summary_log: Some(dir.join("log")),
        };
        let (mut out, mut err) = (vec![], vec![]);
        let code = finish(
            "votes",
            week(),
            &outputs,
            at("2026-12-02T00:21:07Z"),
            Err(anyhow::anyhow!("the window has not settled")),
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(code, 3);
        let written = std::fs::read_to_string(dir.join("2026-12-02-votes.txt")).unwrap();
        assert_eq!(written, "polis-shadow: the window has not settled\n");
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("the window has not settled")
        );
        let log = std::fs::read_to_string(dir.join("log")).unwrap();
        assert!(
            log.starts_with("2026-12-02T00:21:07Z votes ERROR exit=3 window="),
            "{log}"
        );
        assert!(
            !log.contains("settled"),
            "the error's text stays out of the summary: {log}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn without_the_options_run_prints_and_fails_as_before() {
        let (mut out, mut err) = (vec![], vec![]);
        let code = finish(
            "votes",
            week(),
            &Outputs::default(),
            0,
            Ok(report(Verdict::Examine, vec![])),
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(code, 4);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "polis-shadow: the report\nVERDICT: x\n"
        );
        assert!(
            finish(
                "votes",
                week(),
                &Outputs::default(),
                0,
                Err(anyhow::anyhow!("boom")),
                &mut vec![],
                &mut vec![]
            )
            .is_err()
        );
    }

    #[test]
    fn run_takes_a_report_directory_and_a_summary_log() {
        let parse = |args: &str| {
            parse_args_at(
                args.split_whitespace().map(str::to_owned),
                at("2026-12-02T00:20:00Z"),
            )
        };
        let rest = "--log-group g --db-instance d --load-balancer l";
        match parse(&format!(
            "run --route votes --last-days 7 {rest} --report-dir /var/lib/w/shadow --summary-log /var/lib/w/shadow-daily.log"
        ))
        .unwrap()
        {
            Command::Run(args, outputs) => {
                assert_eq!(args.window, week());
                assert_eq!(
                    outputs,
                    Outputs {
                        report_dir: Some("/var/lib/w/shadow".into()),
                        summary_log: Some("/var/lib/w/shadow-daily.log".into()),
                    }
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(parse("report --route votes --results r --report-dir d").is_err());
        assert!(parse("queries --summary-log f").is_err());
    }
}
