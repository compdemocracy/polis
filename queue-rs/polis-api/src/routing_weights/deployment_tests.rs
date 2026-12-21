#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn the_hook_uses_the_library_text_for_stored_weights() {
    let hook = include_str!("../../../../scripts/after_install.sh");
    assert!(hook.contains(&ParamSet::StoredWeights1.to_plain()));
}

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
    both.insert(RULES.into(), rule.clone());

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
timeout() {{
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
    let mut explicit = both.clone();
    explicit.insert(RULES.into(), format!("{rule}\tbase-counts:lag-0"));
    run(&explicit, [true, true], None);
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
        (RULES.into(), other.clone(), "scores_rule_or_policy_differs"),
        (
            RULES.into(),
            format!("{other}\tbase-counts:lag-0"),
            "scores_rule_or_policy_differs",
        ),
        (
            RULES.into(),
            format!("{rule}\tbase-counts:lag-1"),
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
    let mut withdrawn = both.clone();
    withdrawn.remove(load::ENV_PASSWORD_FILE);
    withdrawn.insert("POLIS_API_ROUTING_READER_WITHDRAWN".into(), "1".into());
    run(&withdrawn, [false, false], Some("routing_reader_withdrawn"));
    run(&job, [false, false], None);
    run(&Settings::new(), [false, false], None);
    std::fs::remove_dir_all(dir).unwrap();
}

// The hook renames within one directory. Use a single rename even when
// the host's mv lacks -T. A separate directory check would race the move.
fn install_test_mv(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    let mv = bin.join("mv");
    fs::write(
        &mv,
        r#"#!/bin/sh
if [ "$#" -eq 3 ] && [ "$1" = -fT ]; then
    exec python3 -I -c 'import os, sys; os.replace(*sys.argv[1:])' "$2" "$3"
fi
exec /bin/mv "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&mv, fs::Permissions::from_mode(0o700)).unwrap();
    mv
}

fn check_password_rename(dir: &Path, mv: &Path) {
    let source = dir.join("password.new");
    let target = dir.join("password");
    let run = |flag| {
        Command::new(mv)
            .arg(flag)
            .arg(&source)
            .arg(&target)
            .output()
            .unwrap()
    };

    fs::write(&target, "previous").unwrap();
    fs::write(&source, "replacement").unwrap();
    let inode = fs::metadata(&source).unwrap().ino();
    assert!(run("-fT").status.success());
    assert!(!source.exists());
    assert_eq!(fs::metadata(&target).unwrap().ino(), inode);
    assert_eq!(fs::read(&target).unwrap(), b"replacement");

    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(&source, "pending").unwrap();
    assert!(!run("-fT").status.success());
    assert_eq!(fs::read(&source).unwrap(), b"pending");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

    // Other moves retain ordinary directory semantics.
    assert!(run("-f").status.success());
    assert_eq!(fs::read(target.join("password.new")).unwrap(), b"pending");
}

#[test]
fn fake_mv_replaces_the_password_file_and_refuses_a_directory() {
    let dir = std::env::temp_dir().join(format!("routing-rename-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    check_password_rename(&dir, &install_test_mv(&dir));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn real_mv_matches_the_password_rename_when_no_target_directory_is_supported() {
    let dir = std::env::temp_dir().join(format!("routing-mv-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Probe -T with a fresh name, independently of the two cases under test.
    fs::write(dir.join("probe"), "").unwrap();
    if Command::new("mv")
        .current_dir(&dir)
        .args(["-T", "probe", "moved"])
        .output()
        .unwrap()
        .status
        .success()
    {
        check_password_rename(&dir, Path::new("mv"));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn password_cleanup_includes_the_off_path_and_failed_writes() {
    let hook = include_str!("../../../../scripts/after_install.sh");
    let split = hook
        .split_once("REPORT_SETTINGS=/opt/polis/service-settings\n")
        .unwrap()
        .1
        .split_once("# --- Database Configuration")
        .unwrap()
        .0;
    let password = hook
        .split_once("routing_password() {")
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    let dir = std::env::temp_dir().join(format!("routing-inputs-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    install_test_mv(&dir);
    let root = dir.join("settings");
    fs::create_dir(&root).unwrap();
    let run = |record: &str, selected: bool, secret: &str, fail: bool, expected: &str| {
        for file in ["routing-password", "routing-password.new"] {
            fs::write(root.join(file), "previous").unwrap();
        }
        let script = format!(
            r#"set -eo pipefail
PATH="$PWD/../bin:$PATH"
REPORT_SETTINGS=.
sudo() {{
  case "$1" in
    python3) cat > .env ;;
    chown) test "$FAIL" = false ;;
    *) "$@" ;;
  esac
}}
{split}
routing_password() {{{password}
}}
if [ -n "$READER" ]; then routing_password; fi
printf '%s' "$READER"
"#
        );
        let output = Command::new("bash")
            .args(["-c", &script])
            .current_dir(&root)
            .env("PRE_CONFIGURED_ENV", record)
            .env("READER", if selected { "writer" } else { "" })
            .env("SECRET_JSON", secret)
            .env("FAIL", fail.to_string())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(output.stderr.is_empty());
        assert!(!root.join("routing-password.new").exists());
        assert_eq!(
            fs::read(root.join(".env")).unwrap(),
            format!("{record}\n").as_bytes()
        );
        let path = root.join("routing-password");
        if expected == "writer" {
            assert_eq!(fs::read(&path).unwrap(), b"fixture-only\n");
            fs::remove_file(path).unwrap();
        } else {
            assert!(!path.exists());
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    };
    let rule = DivisiveGicParams::default().to_plain();
    let scores = format!("{RULES}={rule}");
    let web = format!("{POST}_RULE={rule}");
    let job = "POLIS_MATH_QUEUE_DATABASE_URL=postgres://job@db.invalid/test";
    let next = "POLIS_API_NEXT_COMMENT_DATABASE_URL=postgres://next@db.invalid/test";
    let reader = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=postgres://reader@db.invalid/test";
    let field = r#"{"routing_weights_password":"fixture-only"}"#;
    for rules in [scores.clone(), web.clone(), format!("{scores}\n{web}")] {
        let record = format!("{rules}\n{job}\n{next}\n{reader}");
        run(&record, false, field, false, "");
        if rules.contains(POST) {
            run(&record, true, field, false, "writer");
            run(&record, true, field, true, "withdrawn");
            run(&record, true, "{}", false, "missing");
        }
        run(&format!("{record}\n{reader}"), false, field, false, "");
    }
    run("MATH_ENV=test", false, field, false, "");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_api_check_uses_a_role_that_cannot_serve_on_older_images() {
    let check = include_str!("../../../../scripts/validate_service.sh")
        .split_once("routing_report() {")
        .unwrap()
        .1
        .split_once("routing_validation()")
        .unwrap()
        .0;
    let script = format!(
        r#"set -euo pipefail
timeout() {{
  case "$*" in
    *"exec -T -e POLIS_API_ROLE=check-routing polis-api /usr/local/bin/polis-api --check-routing-settings") echo "routing settings ok" ;;
    *polis-api-writers*) echo "unexpected output"; return 1 ;;
    *) echo "unexpected output" ;;
  esac
}}
routing_report() {{{check}
routing_report polis-api
routing_report polis-api-writers
routing_report scores-worker"#
    );
    let output = Command::new("bash").args(["-c", &script]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout,b"polis-api: routing settings ok\npolis-api-writers: routing settings refused check_unavailable\nscores-worker: routing settings refused check_unavailable\n");
}

#[test]
fn an_unset_get_rule_and_an_empty_get_rule_both_allow_the_vote_reply() {
    let hook = include_str!("../../../../scripts/after_install.sh");
    let reader = hook
        .split_once("routing_reader() {")
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    let mut model = serde_json::json!({"services": {
        "polis-api-writers":{"environment":{format!("{POST}_RULE"):DivisiveGicParams::default().to_plain()}},
        "polis-api":{"environment":{"POLIS_API_NEXT_COMMENT_READS":"1"}},
        "polis-api-shadow":{"environment":{(load::ENV_DATABASE_URL):"postgres://reader@db.invalid/test"}}
    }});
    for key in ["RULE", "CONVERSATIONS"] {
        model["services"]["polis-api-writers"]["environment"][format!("{GET}_{key}")] = "".into();
    }
    let answer = Command::new("bash")
        .args(["-ec", reader])
        .env("NEXT_COMMENT_SELECTED", "1")
        .env("WEB_MODEL", model.to_string())
        .output()
        .unwrap();
    assert!(answer.status.success());
    assert_eq!(answer.stdout, b"writer\n");
}
