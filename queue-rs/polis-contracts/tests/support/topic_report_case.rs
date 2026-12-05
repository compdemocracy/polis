//! Builds a topic report from a case file, for the tests and the example. A
//! case is `{inputs, rule?, how_groups_differ?, narratives?, statements?}`. A text in a case says
//! only its words and citations: what its job would store with it is filled in
//! here with placeholders ([`made`]), so nothing in a case is a record of a
//! real model call.
use polis_contracts::topic_report::{numbers, Inputs, Invalid, Report, Rule, Texts};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub inputs: Inputs,
    #[serde(default)]
    pub rule: Option<Rule>,
    #[serde(default)]
    pub how_groups_differ: Option<Value>,
    #[serde(default)]
    pub narratives: Vec<Value>,
    #[serde(default)]
    pub statements: Vec<Value>,
}

/// A placeholder for how a text was generated, naming the document it is for.
pub fn made(n: usize, numbers_sha256: &str) -> Value {
    json!({
        "job_id": format!("00000000-0000-4000-8000-{:012}", 100 + n),
        "provider": "example",
        "model": "example-model",
        "effort": "high",
        "instructions": { "version": "example/1", "sha256": "0".repeat(64) },
        "prompt_sha256": "0".repeat(64),
        "numbers_sha256": numbers_sha256,
        "input_tokens": 1000,
        "output_tokens": 100,
        "thinking_tokens": 40,
        "started_at_ms": 1764547201000u64,
        "finished_at_ms": 1764547202000u64,
    })
}

impl Case {
    pub fn report(self) -> Result<Report, Invalid> {
        let numbers = numbers::work_out(&self.inputs, &self.rule.unwrap_or(Rule::PRODUCT))?;
        let sha = numbers.numbers_sha256()?;
        let read = |e: serde_json::Error| Invalid(e.to_string());
        let how_groups_differ = match self.how_groups_differ {
            Some(mut text) => {
                text["offered"] = json!(numbers.groups_offered());
                text["made"] = made(200, &sha);
                Some(serde_json::from_value(text).map_err(read)?)
            }
            None => None,
        };
        let mut narratives = Vec::new();
        for (n, mut text) in self.narratives.into_iter().enumerate() {
            text["made"] = made(n, &sha);
            narratives.push(serde_json::from_value(text).map_err(read)?);
        }
        let mut statements = Vec::new();
        for (n, mut text) in self.statements.into_iter().enumerate() {
            let topic = numbers
                .topics
                .iter()
                .find(|t| text["topic"] == t.id.as_str());
            text["offered"] = json!(topic.map(|t| t.offered(&numbers.rule)));
            text["made"] = made(100 + n, &sha);
            statements.push(serde_json::from_value(text).map_err(read)?);
        }
        numbers.with_texts(Texts {
            how_groups_differ,
            narratives,
            statements,
        })
    }
}
