//! Writes the topic report of a case file (tests/support/topic_report_case.rs):
//!   cargo run -p polis-contracts --example topic_report < case.json > report.json
//! With comment ids after it, the form a reader gets when those are held back:
//!   cargo run -p polis-contracts --example topic_report -- 2 < case.json > reader.json
#[path = "../tests/support/topic_report_case.rs"]
mod case;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let held_back = std::env::args()
        .skip(1)
        .map(|id| id.parse())
        .collect::<Result<_, _>>()?;
    let case: case::Case = serde_json::from_reader(std::io::stdin().lock())?;
    let report = case.report()?;
    report.check()?;
    let report = report.for_reader(&held_back);
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
