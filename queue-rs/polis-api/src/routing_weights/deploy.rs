//! Only the vote writer checks the stored-weights job against its settings.
//! The vote shadow has its own parser.
use super::{load, replies, start};
use crate::post_votes::{CONVERSATIONS_SETTING, Conversations};
use polis_routing_draw::ParamSet;

const POST: &str = "POLIS_API_POST_VOTES_STORED_WEIGHTS";
const GET: &str = "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS";
const RULES: &str = "POLIS_JOBS_ROUTING_RULES";
type Check<T> = Result<T, &'static str>;

// The read service can inherit these settings through its env file.
fn stored_vote_rule(get: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let vote = get("POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE").unwrap_or_default();
    let requested = get(POST).is_some_and(|s| !s.is_empty() && s != "0")
        || !vote.is_empty()
        || get("POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS").is_some_and(|s| !s.is_empty());
    (requested
        && (vote.is_empty()
            || vote.contains("stored-weights")
            || get(RULES).is_some_and(|s| s.contains("stored-weights"))))
    .then_some(vote)
}

// Compare public job inputs without sending its login to the web.
fn combined(get: &impl Fn(&str) -> Option<String>, text: &str) -> Check<()> {
    let worker = get("POLIS_JOBS_ROUTING_WORKER").as_deref() == Some("1");
    let rules = get(RULES).unwrap_or_default();
    if text.is_empty() {
        return Err("missing_stored_weights_rule");
    }
    if text != ParamSet::StoredWeights1.to_plain() {
        return Err("invalid_stored_weights_rule");
    }
    if get(POST).as_deref() != Some("1") {
        return Err("incomplete_stored_weights_switches");
    }
    if !worker {
        return Err("scores_worker_required");
    }
    if rules != text {
        return Err("scores_rule_or_policy_differs");
    }
    let Conversations::Listed(codes) =
        Conversations::parse(get(&format!("{POST}_CONVERSATIONS")).as_deref())
            .map_err(|_| "invalid_stored_weights_conversations")?;
    if codes.is_empty() {
        return Err("stored_weights_conversations_missing");
    }
    let allowed = Conversations::parse(get(CONVERSATIONS_SETTING).as_deref())
        .map_err(|_| "invalid_vote_scope")?;
    if !codes.iter().all(|code| allowed.answers(code)) {
        return Err("stored_weights_conversation_outside_vote_scope");
    }
    let label = get("MATH_PYTHON_ENV")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "python".into());
    if get("MATH_ENV").as_deref() != Some(&label) {
        return Err("scores_math_label_differs");
    }
    if get("POLIS_JOBS_ROUTING_EVERY_UPDATES").is_some_and(|s| !s.is_empty() && s != "1") {
        return Err("stored_weights_need_every_update");
    }
    let jobs = get("POLIS_JOBS_ROUTING_CONVERSATIONS").unwrap_or_default();
    let mut ids = std::collections::BTreeSet::new();
    if !jobs.split(',').all(|s| {
        s.trim()
            .parse::<i32>()
            .is_ok_and(|n| n > 0 && ids.insert(n))
    }) || ids.len() > 1000
        || ids.len()
            != get(&format!("{POST}_CONVERSATIONS"))
                .unwrap_or_default()
                .split(',')
                .count()
    {
        return Err("scores_conversations_missing_or_different_count");
    }
    if get(start::ENV_QUEUE_ENV).is_some_and(|s| !s.is_empty())
        && get("POLIS_ROUTING_QUEUE_ENV") != get(start::ENV_QUEUE_ENV)
    {
        return Err("scores_queue_differs");
    }
    Ok(())
}

fn connections(get: &impl Fn(&str) -> Option<String>) -> Check<()> {
    let connector = |name| {
        get(name)
            .and_then(|s| s.parse::<postgres::Config>().ok())
            .ok_or("missing_database_connector")
    };
    let primary = connector("DATABASE_URL")?;
    let scores = connector(load::ENV_DATABASE_URL)?;
    let reply = connector("POLIS_API_POST_VOTES_DATABASE_URL")?;
    for db in [&scores, &reply] {
        if db.get_hosts() != primary.get_hosts()
            || db.get_ports() != primary.get_ports()
            || db.get_dbname() != primary.get_dbname()
        {
            return Err("routing_requires_primary");
        }
    }
    if scores.get_user().is_none()
        || scores.get_password().is_some()
        || get(load::ENV_PASSWORD_FILE).as_deref() != Some("/run/secrets/routing-weights")
    {
        return Err("routing_reader_needs_private_password_file");
    }
    for name in [
        "DATABASE_URL",
        "POLIS_API_DATABASE_URL",
        "READ_ONLY_DATABASE_URL",
        "POLIS_API_POST_VOTES_DATABASE_URL",
        "POLIS_API_NEXT_COMMENT_DATABASE_URL",
    ] {
        if get(name).is_some_and(|v| !v.is_empty())
            && connector(name)?.get_user() == scores.get_user()
        {
            return Err("routing_reader_needs_dedicated_login");
        }
    }

    Ok(())
}

fn check(get: &impl Fn(&str) -> Option<String>, verify: impl FnOnce() -> Check<()>) -> Check<bool> {
    let Some(rule) = stored_vote_rule(get) else {
        return Ok(true);
    };
    if get("POLIS_API_POST_VOTES").as_deref() != Some("1") {
        return Ok(false);
    }
    combined(get, &rule)?;
    let routes = get("RUST_API_ROUTES").unwrap_or_default();
    if !routes
        .split([',', ' ', '\t', '\r', '\n'])
        .any(|r| r == "postVotes")
    {
        return Err("post_votes_route_required");
    }
    if get(load::ENV_PASSWORD_FILE).is_none_or(|v| v.is_empty()) {
        return Err(
            if get("POLIS_API_ROUTING_READER_WITHDRAWN").as_deref() == Some("1") {
                "routing_reader_withdrawn"
            } else {
                "routing_reader_password_missing"
            },
        );
    }
    if get(load::ENV_DATABASE_URL).is_none_or(|s| s.trim().is_empty()) {
        return Err("routing_reader_connection_missing");
    }
    let queue = get(start::ENV_QUEUE_ENV).unwrap_or_default();
    if queue.trim().is_empty() {
        return Err("routing_queue_missing");
    }
    let math = get("POLIS_MATH_QUEUE_ENV")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "math-1".into());
    if queue.trim() == math.trim() {
        return Err("routing_queue_collision");
    }
    connections(get)?;
    if get(load::ENV_CACHE_BYTES)
        .and_then(|s| s.parse::<u64>().ok())
        .is_none_or(|n| n == 0)
    {
        return Err("routing_cache_bytes_required");
    }
    verify().map(|()| true)
}

// Check mount access without consuming the reader password.
fn verify_mount(path: &str) -> Check<()> {
    let file = std::fs::File::open(path)
        .and_then(|f| f.metadata())
        .map_err(|_| "routing_password_mount_unreadable")?;
    if !file.is_file() || file.len() == 0 {
        return Err("routing_password_mount_empty");
    }
    Ok(())
}

fn verify_loader() -> Check<()> {
    let get = |key: &str| std::env::var(key).ok();
    verify_mount("/run/secrets/routing-weights")?;
    // Validate the passwordless DSN and CA through the real loader, without login.
    let label = get("MATH_ENV").ok_or("math_label_required")?;
    start::Start::from_settings_for_rule(
        |name| {
            if name == load::ENV_PASSWORD_FILE {
                None
            } else {
                get(name)
            }
        },
        "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE",
        &label,
        std::sync::Arc::new(|_| {}),
    )
    .ok_or("routing_loader_settings_refused")?;
    crate::isolated_routing_lookup_pool().map_err(|_| "routing_lookup_settings_refused")?;
    Ok(())
}

fn admit(result: Check<bool>, counts: Option<&replies::Counts>, log: load::LogSink) -> bool {
    result.unwrap_or_else(|reason| {
        if let Some(counts) = counts {
            counts.refused(reason);
        }
        start::not_started(&log, reason);
        false
    })
}

/// The vote writer can always use its ordinary draw. Only this rule needs
/// the reads login to check the stored vote time after commit.
pub(crate) fn allow_vote_reply(
    scores: &start::StoredScores,
    can_read_vote_time: bool,
    counts: &replies::Counts,
    log: load::LogSink,
) -> bool {
    let result = if scores.is_stored_weights() && !can_read_vote_time {
        Err("missing_last_vote_timestamp_select")
    } else {
        Ok(true)
    };
    admit(result, Some(counts), log)
}

/// GET cannot check a stored-weights/1 plan against the current math update.
/// Refuse it before starting a loader or sharing the vote writer's loader.
pub(crate) fn allow_next_comment_reply(
    get: impl Fn(&str) -> Option<String>,
    counts: &replies::Counts,
    log: load::LogSink,
) -> bool {
    if get("POLIS_API_NEXT_COMMENT_READS").as_deref() != Some("1")
        || get(GET).as_deref() != Some("1")
    {
        return false;
    }
    let rule = start::rule_text(get("POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE").as_deref());
    let result = if rule == Some(ParamSet::StoredWeights1.to_plain()) {
        Err("missing_next_comment_math_update_check")
    } else {
        Ok(true)
    };
    admit(result, Some(counts), log)
}

pub(crate) fn allow_live(get: impl Fn(&str) -> Option<String>, log: load::LogSink) -> bool {
    let counts = if get("POLIS_API_POST_VOTES").as_deref() == Some("1") {
        Some(&replies::POST)
    } else if get("POLIS_API_NEXT_COMMENT_READS").as_deref() == Some("1") {
        Some(&replies::GET)
    } else {
        None
    };
    admit(check(&get, verify_loader), counts, log)
}

fn verdict(result: Check<bool>) -> String {
    match result {
        Ok(_) => "routing settings ok".into(),
        Err(reason) => format!("routing settings refused {reason}"),
    }
}

pub(crate) fn check_main() -> i32 {
    println!(
        "{}",
        verdict(check(&|key| std::env::var(key).ok(), verify_loader))
    );
    0
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::BTreeMap;

    fn check_next_comment_loader(switch: Option<&str>, rule: Option<&str>, expected: Check<bool>) {
        let get = |key: &str| match key {
            "POLIS_API_NEXT_COMMENT_READS" => Some("1".into()),
            GET => switch.map(str::to_owned),
            "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE" => rule.map(str::to_owned),
            _ => panic!("unexpected setting"),
        };
        let counts = replies::Counts::default();
        let (log, lines) = start::tests::lines();
        assert_eq!(
            allow_next_comment_reply(get, &counts, log),
            expected == Ok(true)
        );
        let lines = lines.lock().unwrap();
        if let Err(reason) = expected {
            assert_eq!(
                *lines,
                [serde_json::json!({"event": "routing_weights_not_started", "reason": reason})]
            );
            assert_eq!(
                crate::js::stringify(&counts.refusal().unwrap()),
                serde_json::json!({"reason": reason}).to_string()
            );
        } else {
            assert!(lines.is_empty());
            assert!(counts.refusal().is_none());
        }
    }

    #[test]
    fn next_comment_refuses_stored_weights_by_name_or_canonical_text() {
        for rule in ["stored-weights/1", &ParamSet::StoredWeights1.to_plain()] {
            check_next_comment_loader(
                Some("1"),
                Some(rule),
                Err("missing_next_comment_math_update_check"),
            );
        }
    }

    #[test]
    fn next_comment_refuses_the_default_stored_weights_rule() {
        for rule in [None, Some(""), Some("  ")] {
            check_next_comment_loader(
                Some("1"),
                rule,
                Err("missing_next_comment_math_update_check"),
            );
        }
    }

    #[test]
    fn next_comment_selection_off_leaves_the_loader_off_without_a_refusal() {
        for switch in [None, Some("0")] {
            for rule in [None, Some("stored-weights/1")] {
                check_next_comment_loader(switch, rule, Ok(false));
            }
        }
    }

    pub(super) fn stored_settings() -> BTreeMap<String, String> {
        let rule = ParamSet::StoredWeights1.to_plain();
        [
            ("POLIS_JOBS_ROUTING_WORKER", "1"),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS", "1"),
            (RULES, &rule),
            ("POLIS_ROUTING_QUEUE_ENV", "scores"),
            ("MATH_ENV", "python"),
            ("RUST_API_ROUTES", "postVotes,nextComment"),
            ("POLIS_API_POST_VOTES", "1"),
            (CONVERSATIONS_SETTING, "2example00"),
            (POST, "1"),
            ("POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE", &rule),
            (
                "POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS",
                "2example00",
            ),
            ("DATABASE_URL", "postgres://app@db.invalid/test"),
            (
                "POLIS_API_POST_VOTES_DATABASE_URL",
                "postgres://app@db.invalid/test",
            ),
            (load::ENV_DATABASE_URL, "postgres://reader@db.invalid/test"),
            (load::ENV_PASSWORD_FILE, "/run/secrets/routing-weights"),
            (start::ENV_QUEUE_ENV, "scores"),
            (load::ENV_CACHE_BYTES, "67108864"),
            (load::ENV_MAX_STALE_SECS, "60"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect()
    }

    #[test]
    fn stored_job_alone_then_vote_writer_then_off() {
        let settings = stored_settings();
        let mut job = settings.clone();
        job.retain(|key, _| !key.starts_with(POST) && !key.starts_with("POLIS_API_ROUTING_"));
        let off = BTreeMap::new();
        for values in [&off, &job, &settings, &job, &off] {
            let get = |k: &str| values.get(k).cloned();
            let mut verified = false;
            let result = check(&get, || {
                verified = true;
                Ok(())
            });
            assert_eq!(verdict(result), "routing settings ok");
            assert_eq!(verified, values.contains_key(POST));
            assert_eq!(result.unwrap() && values.contains_key(POST), verified);
        }
        // The read service inherits the selectors but has no vote switch.
        let mut read = settings;
        read.remove("POLIS_API_POST_VOTES");
        read.remove(load::ENV_PASSWORD_FILE);
        read.insert(GET.into(), "1".into());
        read.insert(format!("{GET}_RULE"), ParamSet::StoredWeights1.to_plain());
        read.insert("POLIS_API_NEXT_COMMENT_READS".into(), "1".into());
        assert_eq!(
            check(&|k| read.get(k).cloned(), || unreachable!()),
            Ok(false)
        );
    }

    #[test]
    fn stored_vote_with_an_empty_rule_is_refused_even_with_a_uniform_job() {
        let mut settings = stored_settings();
        settings.insert(format!("{POST}_RULE"), String::new());
        settings.insert(RULES.into(), ParamSet::Uniform1.to_plain());
        let result = check(&|k| settings.get(k).cloned(), || unreachable!());
        assert_eq!(result, Err("missing_stored_weights_rule"));
    }

    #[test]
    fn stored_vote_refusals_name_the_problem_and_leave_the_loader_off() {
        let settings = stored_settings();
        let text = &settings[RULES];
        let other = ParamSet::Uniform1.to_plain();
        let mixed = format!("{text}\n{other}");
        let vote_rule = "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE";
        let scope = "POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS";
        let count = "scores_conversations_missing_or_different_count";
        let differs = "scores_rule_or_policy_differs";
        for (key, value, reason) in [
            (POST, "0", "incomplete_stored_weights_switches"),
            (vote_rule, "", "missing_stored_weights_rule"),
            (vote_rule, "stored-weights/1", "invalid_stored_weights_rule"),
            (
                vote_rule,
                &ParamSet::Uniform1.to_plain(),
                "invalid_stored_weights_rule",
            ),
            (
                vote_rule,
                &format!(" {text}"),
                "invalid_stored_weights_rule",
            ),
            ("POLIS_JOBS_ROUTING_WORKER", "0", "scores_worker_required"),
            (RULES, "", differs),
            (RULES, &other, differs),
            (RULES, &mixed, differs),
            (RULES, &format!("{text}\n{text}"), differs),
            (RULES, &format!("{text}\tbase-counts:lag-0"), differs),
            (
                "POLIS_JOBS_ROUTING_EVERY_UPDATES",
                "2",
                "stored_weights_need_every_update",
            ),
            ("MATH_PYTHON_ENV", "other", "scores_math_label_differs"),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS", "1,2", count),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS", "0", count),
            (scope, "", "stored_weights_conversations_missing"),
            (
                scope,
                "2example00,2example00",
                "invalid_stored_weights_conversations",
            ),
            (
                CONVERSATIONS_SETTING,
                "",
                "stored_weights_conversation_outside_vote_scope",
            ),
            (
                "RUST_API_ROUTES",
                "nextComment",
                "post_votes_route_required",
            ),
            ("POLIS_ROUTING_QUEUE_ENV", "other", "scores_queue_differs"),
            (start::ENV_QUEUE_ENV, "", "routing_queue_missing"),
            ("POLIS_MATH_QUEUE_ENV", "scores", "routing_queue_collision"),
            (
                load::ENV_DATABASE_URL,
                "",
                "routing_reader_connection_missing",
            ),
            (
                load::ENV_DATABASE_URL,
                &settings["DATABASE_URL"],
                "routing_reader_needs_dedicated_login",
            ),
            (
                load::ENV_PASSWORD_FILE,
                "",
                "routing_reader_password_missing",
            ),
            (load::ENV_CACHE_BYTES, "0", "routing_cache_bytes_required"),
        ] {
            let mut bad = settings.clone();
            bad.insert(key.into(), value.into());
            let result = check(&|k| bad.get(k).cloned(), || unreachable!());
            assert_eq!(
                verdict(result),
                format!("routing settings refused {reason}"),
                "{key}"
            );
            let counts = replies::Counts::default();
            let (log, lines) = start::tests::lines();
            assert!(!admit(result, Some(&counts), log));
            assert!(counts.refusal().is_some());
            assert_eq!(lines.lock().unwrap()[0]["reason"], reason);
        }
        let mut mixed_job = settings;
        mixed_job.insert(RULES.into(), mixed);
        mixed_job.insert(vote_rule.into(), other);
        assert_eq!(
            check(&|k| mixed_job.get(k).cloned(), || unreachable!()),
            Err("invalid_stored_weights_rule")
        );
    }

    #[test]
    fn stored_vote_reader_distinguishes_missing_withdrawn_and_unreadable_mounts() {
        let mut values = stored_settings();
        let result = check(&|k| values.get(k).cloned(), || verify_mount(""));
        assert_eq!(result, Err("routing_password_mount_unreadable"));
        values.retain(|k, _| !k.starts_with("POLIS_API_ROUTING_"));
        let refused = |settings: &BTreeMap<String, String>| {
            check(&|k| settings.get(k).cloned(), || unreachable!())
        };
        assert_eq!(refused(&values), Err("routing_reader_password_missing"));
        values.insert("POLIS_API_ROUTING_READER_WITHDRAWN".into(), "1".into());
        assert_eq!(refused(&values), Err("routing_reader_withdrawn"));
    }

    #[test]
    fn stored_vote_check_timeout_discards_an_incomplete_answer() {
        let report = include_str!("../../../../scripts/validate_service.sh")
            .split_once("routing_report() {")
            .unwrap()
            .1
            .split_once("routing_validation()")
            .unwrap()
            .0;
        let output = std::process::Command::new("bash")
            .args([
                "-c",
                &format!(
                    r#"set -euo pipefail
timeout() {{
  echo "routing settings ok"
  return 124
}}
routing_report() {{{report}
routing_report polis-api-writers
routing_report scores-worker"#
                ),
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            output.stdout,
            b"polis-api-writers: routing settings refused check_unavailable\nscores-worker: routing settings refused check_unavailable\n"
        );
    }

    #[test]
    fn a_mismatched_job_refuses_the_loader_without_logging_the_rule() {
        let mut settings = stored_settings();
        settings.insert(RULES.into(), ParamSet::Uniform1.to_plain());
        let (log, lines) = start::tests::lines();
        let result = check(&|k| settings.get(k).cloned(), || unreachable!());
        assert!(!admit(result, Some(&replies::Counts::default()), log));
        assert_eq!(
            *lines.lock().unwrap(),
            [
                serde_json::json!({"event":"routing_weights_not_started", "reason":"scores_rule_or_policy_differs"})
            ]
        );
    }

    #[test]
    fn reader_requires_a_distinct_login_a_private_mount_and_primary_visibility() {
        let settings = BTreeMap::from([
            ("DATABASE_URL", "postgres://app@db.invalid:5432/test"),
            (
                "POLIS_API_POST_VOTES_DATABASE_URL",
                "postgres://app@db.invalid:5432/test",
            ),
            (
                "POLIS_API_NEXT_COMMENT_DATABASE_URL",
                "postgres://next@db.invalid:5432/test",
            ),
            (
                load::ENV_DATABASE_URL,
                "postgres://reader@db.invalid:5432/test",
            ),
            (load::ENV_PASSWORD_FILE, "/run/secrets/routing-weights"),
        ]);
        assert!(connections(&|k| settings.get(k).map(ToString::to_string)).is_ok());
        for (name, value) in [
            (load::ENV_PASSWORD_FILE, ""),
            (load::ENV_DATABASE_URL, settings["DATABASE_URL"]),
            (
                load::ENV_DATABASE_URL,
                "postgres://reader@other.invalid:5432/test",
            ),
            ("READ_ONLY_DATABASE_URL", settings[load::ENV_DATABASE_URL]),
        ] {
            let mut wrong = settings.clone();
            wrong.insert(name, value);
            assert!(connections(&|k| wrong.get(k).map(ToString::to_string)).is_err());
        }
    }

    #[test]
    fn the_shared_splitter_receives_the_entire_record() {
        use std::process::Command;
        let hook = include_str!("../../../../scripts/after_install.sh");
        let feed = hook
            .split_once("REPORT_SETTINGS=/opt/polis/service-settings\n")
            .unwrap()
            .1
            .split_once(" | sudo python3 scripts/topic-report-environment.py split")
            .unwrap()
            .0;
        let rule = ParamSet::StoredWeights1.to_plain();
        let settings = format!("{POST}_RULE={rule}\n{GET}_RULE={rule}\n{RULES}={rule}\n");
        let urls = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=postgres://reader@db.invalid/test\nPOLIS_MATH_QUEUE_DATABASE_URL=postgres://worker@db.invalid/test\nPOLIS_API_NEXT_COMMENT_DATABASE_URL=postgres://next@db.invalid/test";
        for record in [
            "MATH_ENV=test".to_owned(),
            format!("{settings}{urls}"),
            format!("{settings}{urls}\n{urls}"),
            format!("{settings}SERVER_ENV_FILE=other\n{urls}"),
        ] {
            let output = Command::new("bash")
                .args(["-ec", feed])
                .env("PRE_CONFIGURED_ENV", &record)
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, format!("{record}\n").as_bytes());
            assert!(output.stderr.is_empty());
        }
    }

    #[test]
    fn composed_reader_is_private_to_the_vote_writer() {
        use serde_json::json;
        let rule = ParamSet::StoredWeights1.to_plain();
        let mut model = json!({"services":{
            "polis-api-writers":{"environment":{format!("{POST}_RULE"):&rule, (POST):"1"}},
            "polis-api":{"environment":{format!("{GET}_RULE"):&rule, (GET):"1", "POLIS_API_NEXT_COMMENT_READS":"1"}},
            "polis-api-shadow":{"environment":{(load::ENV_DATABASE_URL):"postgres://reader@db.invalid/test"}}
        }});
        let selected = |model: &serde_json::Value| {
            let hook = include_str!("../../../../scripts/after_install.sh");
            let reader = hook
                .split_once("routing_reader() {")
                .unwrap()
                .1
                .split_once("\n}")
                .unwrap()
                .0;
            let output = std::process::Command::new("bash")
                .args(["-c", reader])
                .env("WEB_MODEL", model.to_string())
                .env("STORED_WEIGHTS_RULE", &rule)
                .output()
                .unwrap();
            assert!(output.stderr.is_empty());
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(selected(&model), "stored\n");
        model["services"]["polis-api-writers"]["environment"][POST] = "0".into();
        assert_eq!(selected(&model), "");
        model["services"]["polis-api-writers"]["environment"][POST] = "1".into();
        for url in [
            "postgres://reader:example@db.invalid/test",
            "postgres://reader@db.invalid/test?password=example",
            "postgres://reader@db.invalid/test?%70assword=example",
            "",
        ] {
            model["services"]["polis-api-shadow"]["environment"][load::ENV_DATABASE_URL] =
                url.into();
            assert_eq!(selected(&model), "withdrawn\n");
        }
        for rule in [
            "",
            "stored-weights/unknown",
            r#"{"rule":"stored-weights/1","other":"uniform/1"}"#,
        ] {
            model["services"]["polis-api-writers"]["environment"][format!("{POST}_RULE")] =
                rule.into();
            assert_eq!(selected(&model), "");
        }
    }
}

#[cfg(test)]
#[path = "deployment_tests.rs"]
mod deployment_tests;
