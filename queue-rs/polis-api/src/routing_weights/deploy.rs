//! Both live services receive the web rules. Each still starts only
//! the loader for its own live route. The vote shadow has its own parser.
use super::{load, replies, start};
use crate::post_votes::{CONVERSATIONS_SETTING, Conversations};
use polis_routing_draw::DivisiveGicParams;

const POST: &str = "POLIS_API_POST_VOTES_STORED_WEIGHTS";
const GET: &str = "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS";
const RULES: &str = "POLIS_JOBS_ROUTING_RULES";
type Check<T> = Result<T, &'static str>;

fn web(get: &impl Fn(&str) -> Option<String>) -> Check<Option<String>> {
    let rule = |name: &str| get(&format!("{name}_RULE")).unwrap_or_default();
    let (vote, next) = (rule(POST), rule(GET));
    let requested = |key: &str| {
        get(key).is_some_and(|s| !s.is_empty() && s != "0")
            || !rule(key).is_empty()
            || get(&format!("{key}_CONVERSATIONS")).is_some_and(|s| !s.is_empty())
    };
    if !vote.contains("divisive-gic") && !next.contains("divisive-gic") {
        if !get(RULES).is_some_and(|s| s.contains("divisive-gic"))
            || !(requested(POST) || requested(GET))
        {
            return Ok(None);
        }
        return Err("missing_paired_rule");
    }
    let with_get = requested(GET);
    if (with_get && vote != next) || (next.is_empty() && get(POST).as_deref() != Some("1")) {
        return Err("paired_web_rules_differ");
    }
    let pair = DivisiveGicParams::from_plain(&vote).map_err(|_| "invalid_paired_rule")?;
    if get(POST).as_deref() != Some("1") || (with_get && get(GET).as_deref() != Some("1")) {
        return Err("incomplete_stored_weights_switches");
    }
    let scope = |key| {
        Conversations::parse(get(&format!("{key}_CONVERSATIONS")).as_deref())
            .map_err(|_| "invalid_paired_conversations")
    };
    let Conversations::Listed(codes) = scope(POST)?;
    if codes.is_empty()
        || (with_get
            && get(&format!("{POST}_CONVERSATIONS")) != get(&format!("{GET}_CONVERSATIONS")))
    {
        return Err("paired_conversations_empty_or_different");
    }
    // Only the writer receives the list authorizing votes.
    if get("POLIS_API_POST_VOTES").as_deref() == Some("1") {
        let allowed = Conversations::parse(get(CONVERSATIONS_SETTING).as_deref())
            .map_err(|_| "invalid_vote_scope")?;
        if !codes.iter().all(|code| allowed.answers(code)) {
            return Err("paired_conversation_outside_vote_scope");
        }
    }
    Ok(Some(pair.to_plain()))
}

// A reader may run independently. When the record names a scores job,
// compare its public inputs without sending its login to the web.
fn combined(get: &impl Fn(&str) -> Option<String>, rule: &str) -> Check<()> {
    if get("POLIS_JOBS_ROUTING_WORKER").as_deref() != Some("1")
        && !get(RULES).is_some_and(|s| !s.is_empty())
    {
        return Ok(());
    }
    let expected = format!("{rule}\tbase-counts:lag-0");
    let rules = get(RULES).unwrap_or_default();
    let mut paired = rules
        .lines()
        .filter(|line| line.contains(DivisiveGicParams::NAME));
    if paired.next() != Some(expected.as_str()) || paired.next().is_some() {
        return Err("scores_rule_or_policy_differs");
    }
    let label = get("MATH_PYTHON_ENV")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "python".into());
    if get("MATH_ENV").as_deref() != Some(&label) {
        return Err("scores_math_label_differs");
    }
    if get("POLIS_JOBS_ROUTING_EVERY_UPDATES").is_some_and(|s| !s.is_empty() && s != "1") {
        return Err("paired_scores_need_every_update");
    }
    let workers = get("POLIS_JOBS_ROUTING_CONVERSATIONS").unwrap_or_default();
    let mut ids = std::collections::BTreeSet::new();
    if !workers.split(',').all(|s| {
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

fn connections(get: &impl Fn(&str) -> Option<String>, writer: bool) -> Check<()> {
    let connector = |name| {
        get(name)
            .and_then(|s| s.parse::<postgres::Config>().ok())
            .ok_or("missing_database_connector")
    };
    let primary = connector("DATABASE_URL")?;
    let scores = connector(load::ENV_DATABASE_URL)?;
    let reply = connector(if writer {
        "POLIS_API_POST_VOTES_DATABASE_URL"
    } else {
        "POLIS_API_NEXT_COMMENT_DATABASE_URL"
    })?;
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
    let Some(rule) = web(get)? else {
        return Ok(true);
    };
    combined(get, &rule)?;
    let routes = get("RUST_API_ROUTES").unwrap_or_default();
    let live = |name: &str| {
        routes
            .split([',', ' ', '\t', '\r', '\n'])
            .any(|r| r == name)
    };
    if !live("postVotes") {
        return Err("post_votes_route_required");
    }
    let writer = get("POLIS_API_POST_VOTES").as_deref() == Some("1");
    let reading = live("nextComment")
        && get("POLIS_API_NEXT_COMMENT_READS").as_deref() == Some("1")
        && get(GET).as_deref() == Some("1");
    if !writer && !reading {
        return Ok(false);
    }
    if get(load::ENV_PASSWORD_FILE).is_none_or(|v| v.is_empty()) {
        return Err("routing_reader_password_missing");
    }
    connections(get, writer)?;
    if get(load::ENV_CACHE_BYTES)
        .and_then(|s| s.parse::<u64>().ok())
        .is_none_or(|n| n == 0)
    {
        return Err("routing_cache_bytes_required");
    }
    verify().map(|()| true)
}

fn verify_loader() -> Check<()> {
    let get = |key: &str| std::env::var(key).ok();
    // Check mount access without consuming the reader password. Validate
    // the passwordless DSN and CA through the real loader, without login.
    let file = std::fs::File::open("/run/secrets/routing-weights")
        .and_then(|f| f.metadata())
        .map_err(|_| "routing_password_mount_unreadable")?;
    if !file.is_file() || file.len() == 0 {
        return Err("routing_password_mount_empty");
    }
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

    #[test]
    fn paired_settings_require_one_rule_and_matching_scopes_across_restarts() {
        let rule = DivisiveGicParams::default().to_plain();
        let mut settings = BTreeMap::<String, String>::new();
        let check = |values: &BTreeMap<String, String>| {
            let get = |k: &str| values.get(k).cloned();
            let Some(rule) = web(&get)? else {
                return if get(RULES).is_some() {
                    Err("missing_paired_rule")
                } else {
                    Ok(false)
                };
            };
            combined(&get, &rule)?;
            Ok(true)
        };
        assert_eq!(check(&settings), Ok(false));
        for key in [POST, GET] {
            settings.insert(key.into(), "1".into());
            settings.insert(format!("{key}_CONVERSATIONS"), "2example00".into());
            settings.insert(format!("{key}_RULE"), rule.clone());
        }
        for (key, value) in [
            ("POLIS_API_POST_VOTES", "1"),
            (CONVERSATIONS_SETTING, "2example00"),
            ("POLIS_JOBS_ROUTING_WORKER", "1"),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS", "1"),
            ("MATH_ENV", "python"),
            ("POLIS_ROUTING_QUEUE_ENV", "test"),
            (start::ENV_QUEUE_ENV, "test"),
        ] {
            settings.insert(key.into(), value.into());
        }
        settings.insert(RULES.into(), format!("{rule}\tbase-counts:lag-0"));
        let keys = [format!("{POST}_RULE"), format!("{GET}_RULE"), RULES.into()];
        for keep in &keys {
            let mut partial = settings.clone();
            partial.retain(|k, _| !keys.contains(k) || k == keep);
            assert!(check(&partial).is_err());
        }
        for (key, value) in [
            (keys[0].clone(), start::pair_tests::params().to_plain()),
            (keys[2].clone(), rule.clone()),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS".into(), "1,2".into()),
            ("POLIS_JOBS_ROUTING_EVERY_UPDATES".into(), "2".into()),
            ("MATH_ENV".into(), "different".into()),
            (CONVERSATIONS_SETTING.into(), String::new()),
            (format!("{GET}_CONVERSATIONS"), "2example00,".into()),
            (GET.into(), "0".into()),
        ] {
            let mut bad = settings.clone();
            bad.insert(key, value);
            assert!(check(&bad).is_err());
        }
        let mut invalid = settings.clone();
        for key in &keys[..2] {
            invalid.insert(key.clone(), format!(" {rule}"));
        }
        assert_eq!(check(&invalid), Err("invalid_paired_rule"));
        for _ in 0..2 {
            assert_eq!(check(&settings), Ok(true));
        }
        settings.clear();
        assert_eq!(check(&settings), Ok(false));
        assert_eq!(check(&settings), Ok(false));
    }

    #[test]
    fn a_web_mismatch_refuses_both_loaders_with_one_reason() {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = lines.clone();
        let get = |key: &str| {
            (key == format!("{POST}_RULE")).then(|| DivisiveGicParams::default().to_plain())
        };
        assert!(!allow_live(
            get,
            std::sync::Arc::new(move |line| capture.lock().unwrap().push(line.to_string()))
        ));
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("paired_web_rules_differ"));
        assert!(!lines[0].contains(DivisiveGicParams::NAME));
    }

    #[test]
    fn configuration_uses_the_library_example() {
        let text = DivisiveGicParams::default().to_plain();
        let guide = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/configuration.md"),
        )
        .unwrap();
        assert!(guide.contains(&format!("```json\n{text}\n```")));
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
        for writer in [false, true] {
            assert!(connections(&|k| settings.get(k).map(ToString::to_string), writer).is_ok());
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
                assert!(connections(&|k| wrong.get(k).map(ToString::to_string), writer).is_err());
            }
        }
    }

    #[test]
    fn deploy_splits_one_record_before_any_service_can_inherit_private_connections() {
        use std::process::Command;
        let hook = include_str!("../../../../scripts/after_install.sh");
        let split = hook
            .split_once("PAIRED=0")
            .unwrap()
            .1
            .split_once(" | sudo python3 scripts/topic-report-environment.py split")
            .unwrap()
            .0;
        // End at the printf feeding the existing shared settings splitter.
        let run = |record: &str| {
            Command::new("bash")
                .args(["-ec", &format!("set -o pipefail\nPAIRED=0{split}")])
                .env("PRE_CONFIGURED_ENV", record.trim_end_matches('\n'))
                .output()
                .unwrap()
        };
        let ordinary = "MATH_ENV=test\n";
        assert_eq!(run(ordinary).stdout, ordinary.as_bytes());
        let rule = DivisiveGicParams::default().to_plain();
        let public = format!(
            "{ordinary}{POST}_RULE={rule}\n{GET}_RULE={rule}\n{RULES}={rule}\tbase-counts:lag-0\n"
        );
        let private = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=postgres://reader@db.invalid/test\nPOLIS_MATH_QUEUE_DATABASE_URL=postgres://worker@db.invalid/test\nPOLIS_API_NEXT_COMMENT_DATABASE_URL=postgres://next@db.invalid/test";
        let result = run(&format!("{public}{private}"));
        assert!(result.status.success());
        assert_eq!(result.stdout, public.as_bytes());
        for wrong in [
            format!("{private}\n{private}"),
            format!("SERVER_ENV_FILE=other\n{private}"),
        ] {
            let refused = run(&format!("{public}{wrong}"));
            assert!(!refused.status.success());
            assert!(refused.stdout.is_empty());
            assert!(!String::from_utf8_lossy(&refused.stderr).contains("db.invalid"));
        }
        assert_eq!(run(ordinary).stdout, ordinary.as_bytes());
    }
    #[test]
    fn composed_reader_is_private_to_the_two_live_services() {
        use serde_json::json;
        use std::io::Write;
        use std::process::{Command, Stdio};
        let hook = include_str!("../../../../scripts/after_install.sh");
        let jq_filter = hook
            .split_once("if ! printf '%s' \"$FINAL_WEB_MODEL\" | jq -e '\n")
            .unwrap()
            .1
            .split_once("' >/dev/null 2>&1; then")
            .unwrap()
            .0;
        let accepts = |model: &serde_json::Value| {
            let mut jq = Command::new("jq")
                .args(["-e", jq_filter])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            jq.stdin
                .take()
                .unwrap()
                .write_all(model.to_string().as_bytes())
                .unwrap();
            jq.wait().unwrap().success()
        };
        let url = "postgres://reader@db.invalid/test";
        let live = json!({"environment":{"POLIS_API_ROUTING_WEIGHTS_DATABASE_URL":url,"MATH_ENV":"test"},
            "volumes":[{"target":"/run/secrets/routing-weights","read_only":true}]});
        let model = json!({"services":{"polis-api":live,"polis-api-writers":live,"server":{},"polis-api-shadow":{}}});
        assert!(accepts(&model));
        for service in [
            "server",
            "polis-api-shadow",
            "polis-api-shadow-reads",
            "other",
        ] {
            let mut wrong = model.clone();
            wrong["services"][service] = json!({"environment":{"DATABASE_URL":url}});
            assert!(!accepts(&wrong));
            wrong["services"][service] = json!({"volumes":live["volumes"]});
            assert!(!accepts(&wrong));
        }
        for service in ["polis-api", "polis-api-writers"] {
            let mut wrong = model.clone();
            wrong["services"][service]["volumes"][0]["read_only"] = json!(false);
            assert!(!accepts(&wrong));
        }
    }
}

#[cfg(test)]
#[path = "deployment_tests.rs"]
mod deployment_tests;
