//! Writes the topic report of a case file (tests/support/topic_report_case.rs):
//!   cargo run -p polis-contracts --example topic_report < case.json > report.json
#[path = "../tests/support/topic_report_case.rs"]
mod case;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let case: case::Case = serde_json::from_reader(std::io::stdin().lock())?;
    let report = case.report()?;
    report.check()?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
