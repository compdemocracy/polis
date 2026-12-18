//! `polis-routing-jobs`: runs the routing weights jobs (the comment scores) of
//! the Postgres queue, class `math_compute`, kind `routing_weights`, on the
//! math worker's loop. Exits 0 immediately, reading and opening nothing,
//! unless `POLIS_JOBS_ROUTING_WORKER=1`. Exit 2: invalid configuration. Exit
//! 3: the database lacks the math tables. Exit 4: a step ran past its maximum.
//! `polis-routing-jobs --version` prints the name and the crate version and
//! exits 0 without reading the environment.

// The deploy checks only this worker. An explicit web record on stdin
// can also be compared with the job without opening either connection.
fn check_settings(
    get: impl Fn(&str) -> Option<String>,
    input: impl std::io::Read,
) -> Result<(), &'static str> {
    use polis_math_routing::program::{self, Load};
    let Ok(Load::Ready(_, settings)) = program::load(&get) else {
        return Err("scores_worker_configuration");
    };
    let [pair] = settings.pairs.as_slice() else {
        return Err("one_paired_rule_required");
    };
    const EVERY_UPDATE: u32 = 1;
    if settings.every_updates != EVERY_UPDATE {
        return Err("paired_scores_need_every_update");
    }
    let mut input = std::io::BufReader::new(input);
    if !std::io::BufRead::fill_buf(&mut input)
        .map_err(|_| "unreadable_web_settings")?
        .is_empty()
    {
        let [vote, next, label, votes, reads, scope, get_scope]: [String; 7] =
            serde_json::from_reader(input).map_err(|_| "invalid_web_settings")?;
        if vote != next || vote != pair.to_plain() || votes != "1" || reads != "1" {
            return Err("scores_and_web_rules_differ");
        }
        if settings.math_env != label {
            return Err("scores_math_label_differs");
        }
        if scope.is_empty()
            || scope != get_scope
            || scope.split(',').count() != settings.conversations.len()
        {
            return Err("scores_and_web_scopes_differ");
        }
    }
    if get("POLIS_JOBS_ROUTING_SHADOW_ENV").is_some_and(|s| !s.is_empty())
        && settings
            .conversations
            .iter()
            .any(|&zid| settings.approved_shadow(zid).is_none())
    {
        return Err("invalid_vector_source");
    }
    Ok(())
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--check-routing-settings") {
        // For the disposable check container alone the hook supplies the
        // composed switch here so old images see a disabled worker. A check
        // inside the running service uses its actual environment.
        let selected = std::env::args().nth(2);
        let get = |k: &str| {
            if k == polis_math_routing::program::ENV_SWITCH && selected.is_some() {
                selected.clone()
            } else {
                std::env::var(k).ok()
            }
        };
        if let Err(reason) = check_settings(get, std::io::stdin()) {
            println!("routing settings refused {reason}");
            return;
        }
        println!("routing settings ok");
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("polis-routing-jobs {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    std::process::exit(polis_math_routing::program::run(|k| std::env::var(k).ok()));
}

#[test]
fn check_only_compares_the_worker_parser_with_the_two_effective_web_selections() {
    let rule = polis_routing_draw::DivisiveGicParams::default().to_plain();
    let settings = std::collections::BTreeMap::from([
        ("POLIS_JOBS_ROUTING_WORKER", "1".to_owned()),
        ("QUEUE_DATABASE_URL", "postgresql://x@127.0.0.1:1/x".into()),
        ("QUEUE_ENV", "test".into()),
        ("POLIS_JOBS_TRANSPORT", "loopback".into()),
        ("POLIS_JOBS_ROUTING_CONVERSATIONS", "1".into()),
        ("POLIS_JOBS_ROUTING_MATH_ENV", "test".into()),
        ("POLIS_JOBS_ROUTING_RULES", rule.clone()),
    ]);
    assert!(check_settings(|k| settings.get(k).cloned(), std::io::empty()).is_ok());
    let web = serde_json::json!([rule, rule, "test", "1", "1", "2example00", "2example00"]);
    let check = |values: &std::collections::BTreeMap<&str, String>, web: &serde_json::Value| {
        check_settings(|k| values.get(k).cloned(), web.to_string().as_bytes())
    };
    assert!(check(&settings, &web).is_ok());
    let mut explicit = settings.clone();
    explicit.insert(
        "POLIS_JOBS_ROUTING_RULES",
        format!("{rule}\tbase-counts:lag-0"),
    );
    assert!(check(&explicit, &web).is_ok());
    explicit.insert(
        "POLIS_JOBS_ROUTING_RULES",
        format!("{rule}\tbase-counts:lag-1"),
    );
    assert_eq!(check(&explicit, &web), Err("scores_worker_configuration"));
    for field in 0..7 {
        let mut missing = web.clone();
        missing[field] = serde_json::json!("");
        assert!(check(&settings, &missing).is_err());
    }
    let mut off = settings.clone();
    off.remove("POLIS_JOBS_ROUTING_RULES");
    assert!(check(&off, &web).is_err());
    off.clear();
    assert!(check(&off, &web).is_err());
    assert!(check(&settings, &web).is_ok());
}
