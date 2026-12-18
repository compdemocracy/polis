#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::BTreeMap;
use std::process::Command;

#[test]
fn the_job_and_each_web_reply_can_be_staged_and_cleared_independently() {
    type Settings = BTreeMap<String, String>;
    let rule = DivisiveGicParams::default().to_plain();
    let mut both = Settings::new();
    for (key, value) in [
        ("DATABASE_URL", "postgres://app@db.invalid/test"),
        (
            "POLIS_API_POST_VOTES_DATABASE_URL",
            "postgres://app@db.invalid/test",
        ),
        (
            "POLIS_API_NEXT_COMMENT_DATABASE_URL",
            "postgres://next@db.invalid/test",
        ),
        (load::ENV_DATABASE_URL, "postgres://reader@db.invalid/test"),
        (load::ENV_PASSWORD_FILE, "/run/secrets/routing-weights"),
        (load::ENV_CACHE_BYTES, "67108864"),
        ("POLIS_API_NEXT_COMMENT_READS", "1"),
        ("RUST_API_ROUTES", "postVotes,nextComment"),
        (CONVERSATIONS_SETTING, "2example00"),
        ("POLIS_JOBS_ROUTING_WORKER", "1"),
        ("POLIS_JOBS_ROUTING_CONVERSATIONS", "1"),
        ("MATH_ENV", "python"),
        ("POLIS_ROUTING_QUEUE_ENV", "test"),
        (start::ENV_QUEUE_ENV, "test"),
    ] {
        both.insert(key.into(), value.into());
    }
    for key in [POST, GET] {
        both.insert(key.into(), "1".into());
        both.insert(format!("{key}_CONVERSATIONS"), "2example00".into());
        both.insert(format!("{key}_RULE"), rule.clone());
    }
    both.insert(RULES.into(), format!("{rule}\tbase-counts:lag-0"));

    // Exercise the validation hook's real output and status. Only the
    // container boundary and the mount/CA check are replaced here.
    let dir = std::env::temp_dir().join(format!("routing-validation-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let report = include_str!("../../../../scripts/validate_service.sh")
        .split_once("routing_report() {")
        .unwrap()
        .1
        .split_once("# The Delphi box")
        .unwrap()
        .0;
    let run = |values: &Settings, expected: [bool; 2], reason: Option<&str>| {
        let record = values
            .iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect::<String>();
        std::fs::write(dir.join(".env"), &record).unwrap();
        let mut expected_report = String::new();
        let mut answers = Vec::new();
        let with_get = values.contains_key("POLIS_API_NEXT_COMMENT_READS");
        for (index, service) in ["polis-api-writers", "polis-api"].iter().enumerate() {
            let get = |k: &str| match k {
                "POLIS_API_POST_VOTES" if index == 0 => Some("1".into()),
                "POLIS_API_NEXT_COMMENT_READS" if index == 0 => None,
                _ => values.get(k).cloned(),
            };
            let selected = get(if index == 0 { POST } else { GET }).as_deref() == Some("1");
            let result = check(&get, || Ok(()));
            let counts = replies::Counts::default();
            let (log, lines) = start::tests::lines();
            let serving = admit(result, Some(&counts), log) && selected;
            assert_eq!(serving, expected[index], "{service}: {result:?}");
            let lines = lines.lock().unwrap();
            assert_eq!(lines.len(), usize::from(reason.is_some()));
            let line = if let Some(reason) = reason {
                assert_eq!(
                    lines[0],
                    serde_json::json!({"event":"routing_weights_not_started","reason":reason})
                );
                assert_eq!(
                    crate::js::stringify(&counts.refusal().unwrap()),
                    format!("{{\"reason\":\"{reason}\"}}")
                );
                format!("routing settings refused {reason}")
            } else {
                assert!(counts.refusal().is_none());
                "routing settings ok".to_owned()
            };
            answers.push(verdict(result));
            if values.contains_key(POST) && (index == 0 || with_get) {
                expected_report.push_str(&format!("{service}: {line}\n"));
            }
        }
        // Validate both fleets against the same record, with no web
        // settings passed into the scores job.
        if values.contains_key(RULES) {
            expected_report.push_str("scores-worker: routing settings ok\n");
        }
        let script = format!(
            r#"set -euo pipefail
compose() {{
  case "$*" in
    *scores-worker*) echo "routing settings ok" ;;
    *polis-api-writers*) echo "$VOTE" ;;
    *polis-api*) echo "$GET" ;;
    *) return 1 ;;
  esac
}}
routing_report() {{{report}
POST_VOTES_SELECTED=1
role=server
routing_validation
role=delphi
routing_validation"#
        );
        let output = Command::new("bash")
            .args(["-c", &script])
            .current_dir(&dir)
            .env("VOTE", &answers[0])
            .env("GET", &answers[1])
            .env("NEXT_COMMENT_SELECTED", if with_get { "1" } else { "0" })
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected_report);
    };
    let mut job = both.clone();
    job.retain(|k, _| !k.starts_with(POST) && !k.starts_with(GET));
    run(&Settings::new(), [false, false], None);
    run(&job, [false, false], None);
    let mut readers = both.clone();
    readers.retain(|k, _| !k.starts_with("POLIS_JOBS_ROUTING_"));
    run(&readers, [true, true], None);
    run(&both, [true, true], None);
    let mut votes = both.clone();
    votes.retain(|k, _| !k.starts_with(GET));
    run(&votes, [true, false], None);
    votes.insert("RUST_API_ROUTES".into(), "postVotes".into());
    votes.remove("POLIS_API_NEXT_COMMENT_READS");
    votes.remove("POLIS_API_NEXT_COMMENT_DATABASE_URL");
    run(&votes, [true, false], None);

    let mut missing_rules = both.clone();
    for key in [POST, GET] {
        missing_rules.remove(&format!("{key}_RULE"));
    }
    run(&missing_rules, [false, false], Some("missing_paired_rule"));

    let mut unsupported = both.clone();
    for key in [POST, GET] {
        unsupported.insert(format!("{key}_RULE"), "divisive-gic/unknown".into());
    }
    run(&unsupported, [false, false], Some("invalid_paired_rule"));

    let other = start::pair_tests::params().to_plain();
    for (key, value, reason) in [
        (
            RULES.into(),
            format!("{other}\tbase-counts:lag-0"),
            "scores_rule_or_policy_differs",
        ),
        (
            "MATH_PYTHON_ENV".into(),
            "other".into(),
            "scores_math_label_differs",
        ),
        (
            "POLIS_JOBS_ROUTING_CONVERSATIONS".into(),
            "1,2".into(),
            "scores_conversations_missing_or_different_count",
        ),
        (format!("{GET}_RULE"), other, "paired_web_rules_differ"),
        (GET.into(), "0".into(), "incomplete_stored_weights_switches"),
        (
            start::ENV_QUEUE_ENV.into(),
            "different".into(),
            "scores_queue_differs",
        ),
        (
            format!("{GET}_CONVERSATIONS"),
            String::new(),
            "paired_conversations_empty_or_different",
        ),
        (
            POST.into(),
            String::new(),
            "incomplete_stored_weights_switches",
        ),
        (
            load::ENV_PASSWORD_FILE.into(),
            String::new(),
            "routing_reader_password_missing",
        ),
    ] {
        let mut bad = both.clone();
        bad.insert(key, value);
        run(&bad, [false, false], Some(reason));
    }
    run(&job, [false, false], None);
    run(&Settings::new(), [false, false], None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn private_inputs_follow_each_fleet_and_password_cleanup_includes_the_off_path() {
    use std::fs;
    let hook = include_str!("../../../../scripts/after_install.sh");
    let split = hook
        .split_once("split_routing_connections() {")
        .unwrap()
        .1
        .split_once("unset PRE_CONFIGURED_ENV")
        .unwrap()
        .0;
    let wiring = hook
        .split_once("WEB_PAIRED=0")
        .unwrap()
        .1
        .split_once("unset PRIVATE_CONNECTIONS")
        .unwrap()
        .0;
    let root = std::env::temp_dir().join(format!("routing-inputs-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let run = |role: &str, record: &str, expected: &str, private: &str| {
        for file in ["routing-password", "routing-password.new"] {
            fs::write(root.join(file), "").unwrap();
        }
        let script = format!(
            r#"set -eo pipefail
REPORT_SETTINGS=.
SECRET_JSON='{{}}'
sudo() {{
  if [ "$1" = python3 ]; then cat > .env; else "$@"; fi
}}
split_routing_connections() {{{split}
WEB_PAIRED=0{wiring}
echo "$WEB_PAIRED $SCORES_PAIRED $READER_MOUNT"
"#
        );
        let output = Command::new("bash")
            .args(["-c", &script])
            .current_dir(&root)
            .env("SERVICE_FROM_FILE", role)
            .env("PRE_CONFIGURED_ENV", record)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
        assert!(!root.join("routing-password.new").exists());
        assert!(!root.join("routing-password").exists());
        assert!(
            !fs::read_to_string(root.join(".env"))
                .unwrap()
                .contains("db.invalid")
        );
        let connections = fs::read_to_string(root.join("routing.env")).unwrap_or_default();
        assert_eq!(connections.trim(), private);
    };
    let rule = DivisiveGicParams::default().to_plain();
    let scores = format!("{RULES}={rule}\tbase-counts:lag-0");
    let web = format!("{POST}_RULE={rule}");
    let job = "POLIS_MATH_QUEUE_DATABASE_URL=postgres://job@db.invalid/test";
    let next = "POLIS_API_NEXT_COMMENT_DATABASE_URL=postgres://next@db.invalid/test";
    let reader = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=postgres://reader@db.invalid/test";
    for (rules, server, delphi) in [
        (scores.clone(), "0 0 0", "0 1 0"),
        (web.clone(), "1 0 0", "0 0 0"),
        (format!("{scores}\n{web}"), "1 0 0", "0 1 0"),
    ] {
        let record = format!("{rules}\n{job}\n{next}\n{reader}");
        run("server", &record, server, next);
        run("delphi", &record, delphi, job);
        run("server", &format!("{record}\n{reader}"), server, next);
    }
    run("server", "MATH_ENV=test", "0 0 0", "");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_api_check_uses_a_role_that_cannot_serve_on_older_images() {
    let hook = include_str!("../../../../scripts/after_install.sh");
    let check = hook
        .split_once("check_routing() {")
        .unwrap()
        .1
        .split_once("if [ \"$SCORES_PAIRED\"")
        .unwrap()
        .0;
    let script = format!(
        r#"set -eo pipefail
COMPOSE=(compose)
timeout() {{
  case "$*" in
    *"-e POLIS_API_ROLE=check-routing polis-api --check-routing-settings") echo "routing settings ok" ;;
    *) return 1 ;;
  esac
}}
check_routing() {{{check}
check_routing polis-api"#
    );
    assert!(
        Command::new("bash")
            .args(["-c", &script])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn an_unset_get_rule_and_an_empty_get_rule_both_allow_the_vote_reply() {
    let filter = include_str!("../../../../scripts/after_install.sh")
        .split_once("if ! printf '%s' \"$FINAL_WEB_MODEL\" | jq -e '\n")
        .unwrap()
        .1
        .split_once("' >/dev/null 2>&1; then")
        .unwrap()
        .0;
    let mut live = serde_json::json!({
        "environment": {
            "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL":"postgres://reader@db.invalid/test",
            "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE":DivisiveGicParams::default().to_plain()
        },
        "volumes":[{"target":"/run/secrets/routing-weights","read_only":true}]
    });
    let read = live.clone();
    for key in ["RULE", "CONVERSATIONS"] {
        live["environment"][format!("{GET}_{key}")] = "".into();
    }
    let model = serde_json::json!({"services":{"polis-api":read,"polis-api-writers":live}});
    assert!(
        Command::new("jq")
            .args([
                "-ne",
                "--argjson",
                "model",
                &model.to_string(),
                &format!("$model | ({filter})")
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
}
