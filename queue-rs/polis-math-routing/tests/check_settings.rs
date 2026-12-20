//! Exercise the deployment command, including its status and complete output.
use polis_math_routing::settings::{ENV_CONVERSATIONS, ENV_EVERY_UPDATES, ENV_MATH_ENV, ENV_RULES};
use polis_routing_plan::{DivisiveGicParams, RuleConfig};
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

fn check(rules: &str, cadence: &str, input: &str, refusal: Option<&str>) -> std::io::Result<()> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_polis-routing-jobs"))
        .env_clear()
        .args(["--check-routing-settings", "1"])
        .env("QUEUE_DATABASE_URL", "postgresql://x@127.0.0.1:1/x")
        .env("QUEUE_ENV", "scores")
        .env("POLIS_JOBS_TRANSPORT", "loopback")
        .env(ENV_CONVERSATIONS, "3,7")
        .env(ENV_MATH_ENV, "test")
        .env(ENV_EVERY_UPDATES, cadence)
        .env(ENV_RULES, rules)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or_else(|| std::io::Error::other("missing stdin"))?
        .write_all(input.as_bytes())?;
    let output = child.wait_with_output()?;
    let (status, line) = match refusal {
        None => (0, "routing settings ok\n".to_owned()),
        Some(reason) => (2, format!("routing settings refused {reason}\n")),
    };
    assert_eq!(output.status.code(), Some(status), "{output:?}");
    assert_eq!(output.stdout, line.as_bytes());
    assert!(output.stderr.is_empty());
    Ok(())
}

#[test]
fn the_job_alone_requires_one_exact_rule_and_every_update() -> std::io::Result<()> {
    let single = RuleConfig::StoredWeights1.to_plain();
    let pair = DivisiveGicParams::default().to_plain();
    let other = RuleConfig::Uniform1.to_plain();
    check(&single, "1", "", None)?;
    check(&format!(" {single}"), "1", "", None)?;
    check(&format!("{single}\n"), "1", "", None)?;
    check(&pair, "1", "", None)?;
    for rules in [
        format!("{single}\n{pair}"),
        format!("{pair}\n{single}"),
        format!("{single}\n{other}"),
        other,
    ] {
        check(&rules, "1", "", Some("one_routing_rule_required"))?;
    }
    check(
        &format!("{single}\n{single}"),
        "1",
        "",
        Some("scores_worker_configuration"),
    )?;
    for policy in ["base-counts:lag-0", "base-counts:lag-1", ""] {
        check(
            &format!("{single}\t{policy}"),
            "1",
            "",
            Some("stored_weights_count_policy"),
        )?;
    }
    check(&single, "2", "", Some("stored_weights_need_every_update"))?;
    check(&single, "0", "", Some("scores_worker_configuration"))?;
    check(&pair, "2", "", Some("paired_scores_need_every_update"))
}

#[test]
fn a_comparison_requires_matching_rules_math_label_and_conversations() -> std::io::Result<()> {
    let rule = RuleConfig::StoredWeights1.to_plain();
    let expected = json!([rule, rule, "test", "1", "1", "7,3", "7,3"]);
    check(&rule, "1", &expected.to_string(), None)?;
    for (field, value, reason) in [
        (
            0,
            RuleConfig::Uniform1.to_plain(),
            "scores_and_web_rules_differ",
        ),
        (1, "stored-weights/1".into(), "scores_and_web_rules_differ"),
        (2, "other".into(), "scores_math_label_differs"),
        (3, "0".into(), "scores_and_web_rules_differ"),
        (4, "0".into(), "scores_and_web_rules_differ"),
        (5, "7,4".into(), "scores_and_web_scopes_differ"),
    ] {
        let mut web = expected.clone();
        web[field] = json!(value);
        check(&rule, "1", &web.to_string(), Some(reason))?;
    }
    for scope in ["", "3", "3,3", "3,8", "3,7,8", "3,2example00"] {
        let web = json!([rule, rule, "test", "1", "1", scope, scope]);
        check(
            &rule,
            "1",
            &web.to_string(),
            Some("scores_and_web_scopes_differ"),
        )?;
    }
    check(&rule, "1", "[]", Some("invalid_web_settings"))
}
