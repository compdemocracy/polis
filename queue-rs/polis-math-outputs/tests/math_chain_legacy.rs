//! `math-chain-outputs` (polis-pca-kmeans' `math-chain` with the further
//! outputs) with no further output asked for, pinned byte for byte
//! against the binary as it was before the further outputs were added
//! (`math-chain` at the commit named in `fixtures/math-chain/PROVENANCE.txt`).
//!
//! Two independent warm chains, each update handed the state the update
//! before wrote, over the public battery's vw export (`fixtures/vw/votes.csv`)
//! and the public biodiversity export (`delphi/real_data`, copied into
//! `fixtures/real-data/`), at 14 cuts each:
//! 1, 2, 5, 17 and 60 votes and every ninth of the stream. The recording
//! holds the SHA-256 of each update's whole standard output, final newline
//! included, as the old binary wrote it. This binary, run the same way, must
//! write the same bytes: with `outputs` absent (the old input), and on the vw
//! chain also with `outputs` an empty list and null, which select the same
//! path.
//!
//! To make the recording again from another binary (see PROVENANCE.txt):
//! `MATH_CHAIN_LEGACY_BINARY=<path> cargo test -p polis-math-outputs --test
//! math_chain_legacy -- --ignored --nocapture record_the_legacy_output`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use polis_pca_kmeans::votes::SOURCE_AGREE_EXPORT;
use serde_json::{Value, json};
use support::fixtures::text;
use support::sha256::sha256_hex;

static VW_VOTES: LazyLock<&'static str> = LazyLock::new(|| text("vw/votes.csv"));
static BIODIVERSITY_VOTES: LazyLock<&'static str> =
    LazyLock::new(|| text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"));
static RECORDING: LazyLock<&'static str> = LazyLock::new(|| text("math-chain/legacy-stdout.json"));
static CHAINS: LazyLock<[(&'static str, &'static str); 2]> =
    LazyLock::new(|| [("vw", *VW_VOTES), ("biodiversity", *BIODIVERSITY_VOTES)]);
/// The export's rows as the binary reads them, `[created_ms, pid, tid,
/// vote]`, the vote value as the export writes it (declared by
/// `source_agree`), in time order (a stable sort: equal times keep the
/// file's order).
fn rows(csv: &str) -> Vec<Value> {
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, vote) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut out: Vec<(i64, Value)> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            assert_eq!(cells.len(), header.len(), "a row with a comma inside");
            let ms = cells[time].parse::<i64>().unwrap() * 1000;
            let row = json!([
                ms,
                cells[pid].parse::<i64>().unwrap(),
                cells[tid].parse::<i64>().unwrap(),
                cells[vote].parse::<i64>().unwrap()
            ]);
            (ms, row)
        })
        .collect();
    out.sort_by_key(|(ms, _)| *ms);
    out.into_iter().map(|(_, r)| r).collect()
}

/// 1, 2, 5, 17 and 60 votes, then every ninth of the stream.
fn cuts(n: usize) -> Vec<usize> {
    let mut cuts = vec![1, 2, 5, 17, 60];
    cuts.extend((1..=9).map(|k| n * k / 9));
    cuts
}

/// How the input names the further outputs.
#[derive(Clone, Copy)]
enum Outputs {
    Absent,
    Empty,
    Null,
}

/// The crate's clippy configuration refuses processes and the environment;
/// this test runs the binary itself, so it is the place they are allowed.
#[allow(clippy::disallowed_methods)]
fn run_once(binary: &str, input: &Value) -> Vec<u8> {
    let mut child = Command::new(binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "math-chain refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// One chain's updates: (cut, SHA-256 of the whole standard output, its
/// length in bytes).
fn chain(binary: &str, csv: &str, outputs: Outputs) -> Vec<(usize, String, usize)> {
    let rows = rows(csv);
    let mut state = Value::Null;
    let mut out = vec![];
    for cut in cuts(rows.len()) {
        let mut input = json!({
            "format": "polis-math-chain/1",
            "source_agree": SOURCE_AGREE_EXPORT,
            "votes": rows[..cut],
            "moderated_out": [],
            "state": state,
        });
        match outputs {
            Outputs::Absent => {}
            Outputs::Empty => input["outputs"] = json!([]),
            Outputs::Null => input["outputs"] = Value::Null,
        }
        let stdout = run_once(binary, &input);
        assert_eq!(stdout.last(), Some(&b'\n'), "one line, newline-terminated");
        let doc: Value = serde_json::from_slice(&stdout).unwrap();
        state = doc["state"].clone();
        out.push((cut, sha256_hex(&stdout), stdout.len()));
    }
    out
}

fn recorded(name: &str) -> Vec<(usize, String, usize)> {
    let doc: Value = serde_json::from_str(*RECORDING).unwrap();
    doc["chains"][name]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                usize::try_from(u["cut"].as_u64().unwrap()).unwrap(),
                u["stdout_sha256"].as_str().unwrap().to_owned(),
                usize::try_from(u["bytes"].as_u64().unwrap()).unwrap(),
            )
        })
        .collect()
}

const THIS: &str = env!("CARGO_BIN_EXE_math-chain-outputs");

#[test]
fn the_recording_covers_both_chains_at_every_cut() {
    let doc: Value = serde_json::from_str(*RECORDING).unwrap();
    let names: Vec<&str> = doc["chains"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(names, ["biodiversity", "vw"]);
    for (name, csv) in *CHAINS {
        let cuts_recorded: Vec<usize> = recorded(name).iter().map(|u| u.0).collect();
        assert_eq!(cuts_recorded, cuts(rows(csv).len()), "{name}");
    }
}

#[test]
fn with_no_further_output_the_output_is_the_old_binary_s_byte_for_byte() {
    for (name, csv) in *CHAINS {
        assert_eq!(
            chain(THIS, csv, Outputs::Absent),
            recorded(name),
            "{name}: (cut, SHA-256 of standard output, bytes) against the old binary"
        );
    }
}

#[test]
fn an_empty_or_null_outputs_list_is_the_old_output_too() {
    for outputs in [Outputs::Empty, Outputs::Null] {
        assert_eq!(chain(THIS, *VW_VOTES, outputs), recorded("vw"));
    }
}

/// Writes the recording's JSON to standard output from the binary named by
/// `MATH_CHAIN_LEGACY_BINARY` (never run by default).
#[test]
#[ignore = "makes the recording; needs MATH_CHAIN_LEGACY_BINARY"]
#[allow(clippy::disallowed_methods)]
fn record_the_legacy_output() {
    let binary = std::env::var("MATH_CHAIN_LEGACY_BINARY").expect("MATH_CHAIN_LEGACY_BINARY");
    let mut chains = serde_json::Map::new();
    for (name, csv) in *CHAINS {
        let updates: Vec<Value> = chain(&binary, csv, Outputs::Absent)
            .into_iter()
            .map(|(cut, sha, bytes)| json!({"cut": cut, "stdout_sha256": sha, "bytes": bytes}))
            .collect();
        chains.insert(name.to_owned(), Value::Array(updates));
    }
    println!("*RECORDING {}", json!({"chains": chains}));
}
