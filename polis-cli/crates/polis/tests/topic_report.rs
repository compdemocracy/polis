//! `polis topic report`: a report's topics from the stored topic report,
//! against a fixture HTTP server: the list, one topic, a report with a comment
//! held back, and the route's refusals (off, no report, unknown report, too
//! large, unreadable, shed, a newer document).
use polis_contracts::delphi_topic_report::Refused;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
};

#[allow(dead_code)]
#[path = "../src/topic_report_fixture.rs"]
mod fixture;

const REPORT: &str = "r0examplereportid0000";

fn run(dir: &std::path::Path, args: &[&str]) -> (i32, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_polis"));
    for (key, _) in std::env::vars() {
        if key.starts_with("POLIS_TOKEN_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("POLIS_CONFIG_DIR", dir)
        .args(args)
        .arg("--no-interactive")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let o = cmd.output().unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8(o.stdout).unwrap(),
    )
}

fn server(
    dir: &std::path::Path,
    responses: Vec<(u16, String)>,
) -> std::thread::JoinHandle<Vec<String>> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(
        dir.join("profiles.json"),
        json!({"default":"local","sites":{"local":format!("http://{}",listener.local_addr().unwrap())}})
            .to_string(),
    )
    .unwrap();
    std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let start = std::time::Instant::now();
            let mut socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed().as_secs() < 10, "missing request");
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 8192];
            while !bytes.windows(4).any(|x| x == b"\r\n\r\n") {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            requests.push(String::from_utf8(bytes).unwrap());
            write!(socket,"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        // Nothing more is asked of the site.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            listener.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "an unexpected request"
        );
        requests
    })
}

fn report() -> String {
    fixture::route_body().to_string()
}

fn the_one_read(requests: &[String]) {
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with(&format!(
            "GET /api/v3/delphi/topicReport?report_id={REPORT} "
        )),
        "{}",
        requests[0]
    );
}

#[test]
fn the_list_prints_a_header_and_one_line_per_topic() {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(200, report())]);
    let (code, out) = run(tmp.path(), &["topic", "report", REPORT]);
    the_one_read(&site.join().unwrap());
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with(&format!("Topic report {REPORT}, capture ")))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(lines[at].contains("captured 2025-12-05T20:54:00Z; stale at 2025-12-06T20:54:00Z: 12 new votes, 0 new comments since"), "{out}");
    assert!(
        lines[at + 1].starts_with("5 topics, by importance"),
        "{out}"
    );
    assert_eq!(
        lines[at + 2].split_whitespace().collect::<Vec<_>>(),
        vec![
            "PLACE",
            "ID",
            "COMMENTS",
            "IMPORTANCE",
            "CONSENSUS",
            "DIVIDED",
            "VOTES",
            "INCLUDED",
            "NARRATIVE",
            "STATEMENT",
            "NAME"
        ]
    );
    assert_eq!(lines.len(), at + 3 + 5, "{out}");
    // Public spaces is second by importance, with both its texts written.
    let row: Vec<&str> = lines[at + 4].split_whitespace().collect();
    assert_eq!(&row[..2], &["2", "1_0"], "{out}");
    assert_eq!(&row[8..11], &["written", "written", "Public"], "{out}");
}

#[test]
fn json_keeps_only_the_chosen_columns_of_the_top_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(200, report())]);
    let (code, out) = run(
        tmp.path(),
        &[
            "topic",
            "report",
            REPORT,
            "--sort",
            "consensus",
            "--limit",
            "2",
            "--columns",
            "id,consensus",
            "--json",
        ],
    );
    the_one_read(&site.join().unwrap());
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ok"], true);
    let data = &v["data"];
    assert_eq!(data["report_id"], REPORT);
    assert_eq!(data["freshness"]["status"], "stale");
    assert_eq!(data["topics_total"], 5);
    let topics = data["topics"].as_array().unwrap();
    assert_eq!(topics.len(), 2);
    for t in topics {
        let mut keys: Vec<&String> = t.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, vec!["consensus", "id"]);
    }
    assert!(topics[0]["consensus"].as_f64().unwrap() >= topics[1]["consensus"].as_f64().unwrap());
}

#[test]
fn csv_writes_the_rows_of_a_level() {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(200, report())]);
    let (code, out) = run(
        tmp.path(),
        &[
            "topic",
            "report",
            REPORT,
            "--level",
            "1",
            "--columns",
            "id,level,also",
            "--csv",
        ],
    );
    the_one_read(&site.join().unwrap());
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "also,id,level");
    let mut rows = lines[1..].to_vec();
    rows.sort();
    assert_eq!(rows, vec!["\"[\"\"1_1\"\"]\",0_2,0", "[],1_0,1"]);
}

#[test]
fn one_topic_lists_its_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(200, report()), (200, report())]);
    let (code, out) = run(
        tmp.path(),
        &["topic", "report", REPORT, "--topic", "1_0", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["data"]["topic"]["id"], "1_0");
    assert_eq!(v["data"]["topic"]["statement"], "written");
    let comments = v["data"]["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 5);
    assert_eq!(comments[1]["id"], 1);
    assert_eq!(
        (
            comments[1]["agree"].clone(),
            comments[1]["disagree"].clone()
        ),
        (json!(9), json!(7))
    );
    assert_eq!(comments[1]["stand"], "opposed");
    let (code, out) = run(tmp.path(), &["topic", "report", REPORT, "--topic", "1_0"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("Topic 1_0 \"Public spaces\" (place 2 of 5, level 1)"),
        "{out}"
    );
    assert!(out.contains("Close the main road to cars"), "{out}");
    let requests = site.join().unwrap();
    assert_eq!(requests.len(), 2);
}

fn refused(status: u16, body: Value) -> (i32, Value) {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(status, body.to_string())]);
    let (code, out) = run(tmp.path(), &["topic", "report", REPORT, "--json"]);
    the_one_read(&site.join().unwrap());
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ok"], false, "{out}");
    (code, v["error"].clone())
}

#[test]
fn a_site_that_does_not_serve_the_read_is_exit_8() {
    let (code, error) = refused(404, json!({"error":"Not Found"}));
    assert_eq!(
        (code, error["code"].as_str()),
        (8, Some("capability_unavailable"))
    );
}

#[test]
fn an_unknown_report_is_named() {
    // The contract's own refusal, as the route sends it.
    let (code, error) = refused(
        404,
        serde_json::to_value(Refused::UnknownReport(REPORT.into()).body()).unwrap(),
    );
    assert_eq!(
        (code, error["code"].as_str()),
        (1, Some("report_not_found"))
    );
}

#[test]
fn no_stored_report_is_named() {
    let (code, error) = refused(
        200,
        json!({"status":"success","message":"No topic report is stored for this conversation","report_id":REPORT,"reason":"not_stored"}),
    );
    assert_eq!(
        (code, error["code"].as_str()),
        (1, Some("topic_report_not_stored"))
    );
}

#[test]
fn a_report_too_large_to_send_is_named() {
    let (code, error) = refused(422, serde_json::to_value(Refused::TooLarge.body()).unwrap());
    assert_eq!(
        (code, error["code"].as_str()),
        (1, Some("topic_report_too_large"))
    );
}

#[test]
fn an_unreadable_report_is_the_sites_error() {
    let (code, error) = refused(
        500,
        serde_json::to_value(Refused::Unreadable.body()).unwrap(),
    );
    assert_eq!((code, error["code"].as_str()), (6, Some("server_error")));
}

#[test]
fn a_newer_document_asks_for_an_update() {
    let mut body = fixture::route_body();
    body["schema"] = json!("polis-topic-report/2");
    let (code, error) = refused(200, body);
    assert_eq!(
        (code, error["code"].as_str()),
        (1, Some("topic_report_newer"))
    );
    assert!(
        error["action"].as_str().unwrap().contains("polis update"),
        "{error}"
    );
}

#[test]
fn one_topic_as_csv_writes_its_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(200, report())]);
    let (code, out) = run(
        tmp.path(),
        &[
            "topic",
            "report",
            REPORT,
            "--topic",
            "1_0",
            "--columns",
            "id,agree,disagree,text",
            "--csv",
        ],
    );
    the_one_read(&site.join().unwrap());
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    // Columns in name order, one row per comment, in the topic's order.
    assert_eq!(lines[0], "agree,disagree,id,text", "{out}");
    assert_eq!(lines.len(), 1 + 5, "{out}");
    assert_eq!(lines[2], "9,7,1,Close the main road to cars", "{out}");
}

#[test]
fn a_held_back_comment_withholds_the_texts_and_its_votes() {
    let tmp = tempfile::tempdir().unwrap();
    let site = server(
        tmp.path(),
        vec![(200, fixture::served_body(&[1]).to_string())],
    );
    let (code, out) = run(tmp.path(), &["topic", "report", REPORT]);
    the_one_read(&site.join().unwrap());
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("; 1 comments held back since the capture"),
        "{out}"
    );
    assert!(!out.contains("chosen"), "{out}");
    let spaces: Vec<&str> = out
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some("1_0"))
        .unwrap_or_else(|| panic!("{out}"))
        .split_whitespace()
        .collect();
    // PLACE ID COMMENTS IMPORTANCE CONSENSUS DIVIDED VOTES INCLUDED NARRATIVE STATEMENT
    assert_eq!(spaces[2], "4", "{out}");
    assert_eq!(spaces[6], "61", "{out}");
    assert_eq!(&spaces[8..10], &["withheld", "withheld"], "{out}");
}

#[test]
fn hostile_comment_text_reaches_the_terminal_without_controls() {
    let mut body = fixture::route_body();
    let comments = body["comments"].as_array_mut().unwrap();
    let road = comments.iter_mut().find(|c| c["id"] == 1).unwrap();
    road["text"] = json!("Close\u{1b}[2J the road\u{7}\u{202e} now");
    let tmp = tempfile::tempdir().unwrap();
    let site = server(tmp.path(), vec![(200, body.to_string())]);
    let (code, out) = run(tmp.path(), &["topic", "report", REPORT, "--topic", "1_0"]);
    the_one_read(&site.join().unwrap());
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{out:?}");
    assert!(out.contains("Close[2J the road now"), "{out}");
}

#[test]
fn a_shed_request_is_exit_6_and_not_retried() {
    let (code, error) = refused(
        503,
        json!({"status":"error","message":"polis_err_topic_report_busy"}),
    );
    assert_eq!(
        (code, error["code"].as_str()),
        (6, Some("topic_report_busy"))
    );
}

#[test]
fn input_is_refused_before_any_request() {
    for args in [
        vec!["topic", "report", "../x"],
        vec!["topic", "report", REPORT, "--columns", "id,density"],
        vec!["topic", "report", REPORT, "--topic", "0-3"],
        vec![
            "topic", "report", REPORT, "--topic", "0_3", "--sort", "comments",
        ],
        vec!["topic", "report", REPORT, "--topic", "0_3", "--level", "1"],
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let site = server(tmp.path(), vec![]);
        let mut with_json = args.clone();
        with_json.push("--json");
        let (code, out) = run(tmp.path(), &with_json);
        assert_eq!(code, 2, "{args:?}: {out}");
        assert!(site.join().unwrap().is_empty());
    }
}
