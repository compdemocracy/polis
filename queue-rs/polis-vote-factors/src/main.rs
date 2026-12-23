//! A separate shadow process using the math worker's lease and finish loop.
//! Only a dedicated queue namespace, explicit conversation list and local
//! test transport are supported. This worker cannot claim existing math jobs.
use anyhow::{Result, ensure};
use polis_queue_adapter::jobs::{
    config::{self, Config},
    math::{
        self, Program, Steps, Worker,
        due::{self, MathSettings},
        pace::Pace,
    },
};
use polis_vote_factors::{KIND, admit, steps};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

struct Shadow {
    settings: MathSettings,
    cursor: usize,
    next: Instant,
}
impl Program for Shadow {
    fn steps(&self) -> Steps {
        steps(&self.settings)
    }
    fn configure(&mut self, c: &Config) -> Result<()> {
        ensure!(
            c.env == self.settings.env && c.math_kinds == BTreeSet::from([KIND]),
            "factor_config"
        );
        Ok(())
    }
    fn check_namespace(&self, db: &mut postgres::Client) -> Result<()> {
        // The reaper covers every math kind in this namespace. Include ended
        // chains and conversations outside our list, even on loopback.
        let shared: bool = db
            .query_one(
                "SELECT EXISTS (SELECT FROM public.math_job_chains
                  WHERE env = $1 AND kind <> $2)",
                &[&self.settings.env, &KIND.name()],
            )?
            .try_get(0)?;
        ensure!(!shared, "factor_queue_isolation");
        Ok(())
    }
    fn admit(&mut self, w: &mut Worker, p: &mut Pace) -> Result<()> {
        w.limit_claims(&self.settings.conversations);
        if Instant::now() < self.next {
            return Ok(());
        }
        self.next = Instant::now() + Duration::from_secs(60);
        p.begin_pass();
        let listed: Vec<i32> = self.settings.conversations.iter().copied().collect();
        for _ in 0..listed.len() {
            if p.pass_is_over() {
                break;
            }
            let zid = listed[self.cursor];
            self.cursor = (self.cursor + 1) % listed.len();
            let about = format!("vote_factors {zid}");
            if p.is_aside(&about) {
                continue;
            }
            let start = Instant::now();
            match admit(w.db()?, &self.settings, zid) {
                Ok(_) => p.is_well(&about),
                Err(_) => {
                    eprintln!("vote_factors admission deferred for conversation {zid}");
                    p.set_aside(about, "factor_admission".to_string());
                }
            }
            if !p.after(start.elapsed()) {
                break;
            }
        }
        Ok(())
    }
}

fn load(get: impl Fn(&str) -> Option<String>) -> Result<Option<(Box<Config>, MathSettings)>> {
    if get("POLIS_JOBS_VOTE_FACTORS").as_deref() != Some("1") {
        return Ok(None);
    }
    let namespace = get("POLIS_FACTORS_QUEUE_ENV").unwrap_or_default();
    ensure!(
        namespace.starts_with("factors_")
            && namespace.len() > 8
            && namespace.trim() == namespace
            && [
                "QUEUE_ENV",
                "POLIS_MATH_QUEUE_ENV",
                "POLIS_JOBS_ROUTING_SHADOW_ENV"
            ]
            .iter()
            .all(|key| !get(key).is_some_and(|v| v.trim() == namespace)),
        "factor_queue_isolation"
    );
    let settings = MathSettings::from_env(&namespace, |k| match k {
        due::ENV_CONVERSATIONS => get("POLIS_FACTORS_CONVERSATIONS"),
        due::ENV_MATH_ENV => get("POLIS_FACTORS_MATH_ENV"),
        _ => None,
    })?;
    ensure!(!settings.conversations.is_empty(), "factor_empty_scope");
    let config::Load::Ready(cfg) = config::load(|k| match k {
        "POLIS_JOBS_ENABLED" | "POLIS_JOBS_MATH_WORKER" => Some("1".to_owned()),
        "POLIS_JOBS_WORKER_CLASS" => Some("math_compute".into()),
        "POLIS_JOBS_MATH_KINDS" => Some(KIND.name().into()),
        "POLIS_JOBS_MATH_KEEP_RESULTS" => Some("all".into()),
        "POLIS_JOBS_STAGES" | "POLIS_JOBS_INPUT_BUNDLE" => None,
        "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
        "QUEUE_ENV" => Some(namespace.clone()),
        "QUEUE_DATABASE_URL" => get("POLIS_FACTORS_TEST_DATABASE_URL"),
        _ => None,
    })
    .map_err(|_| anyhow::anyhow!("factor_configuration"))?
    else {
        anyhow::bail!("factor_config")
    };
    Ok(Some((cfg, settings)))
}
fn main() {
    let result = match load(|k| std::env::var(k).ok()) {
        Ok(None) => 0,
        Ok(Some((cfg, settings))) => math::run_program(
            *cfg,
            &mut Shadow {
                settings,
                cursor: 0,
                next: Instant::now(),
            },
        ),
        Err(_) => {
            eprintln!("vote_factors configuration refused");
            math::EXIT_CONFIG
        }
    };
    std::process::exit(result);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn off_reads_nothing_else() {
        for value in [None, Some("0"), Some("true"), Some(" 1")] {
            assert!(matches!(
                load(|k| {
                    assert_eq!(k, "POLIS_JOBS_VOTE_FACTORS");
                    value.map(str::to_owned)
                }),
                Ok(None)
            ));
        }
    }
    fn vars(k: &str) -> Option<String> {
        Some(
            match k {
                "POLIS_JOBS_VOTE_FACTORS" => "1",
                "POLIS_FACTORS_QUEUE_ENV" => "factors_test",
                "POLIS_FACTORS_CONVERSATIONS" => "1",
                "POLIS_FACTORS_MATH_ENV" => "test",
                "POLIS_FACTORS_TEST_DATABASE_URL" => "postgresql://test@127.0.0.1:54321/test",
                "POLIS_JOBS_MATH_KINDS" => "math_pca",
                "POLIS_JOBS_MATH_KEEP_RESULTS" => "1",
                _ => return None,
            }
            .to_owned(),
        )
    }

    fn with_setting(key: &str, value: Option<&str>) -> Result<Option<(Box<Config>, MathSettings)>> {
        load(|k| {
            if k == key {
                value.map(str::to_owned)
            } else {
                vars(k)
            }
        })
    }

    #[test]
    fn own_queue_only() {
        let Ok(Some((c, s))) = load(vars) else {
            panic!("valid config refused")
        };
        assert_eq!(c.math_kinds, BTreeSet::from([KIND]));
        assert_eq!(s.conversations, BTreeSet::from([1]));
        assert_eq!(c.math_keep_results, config::KeepResults::All);
    }

    #[test]
    fn startup_rechecks_the_queue_and_kinds() {
        let Ok(Some((mut cfg, settings))) = load(vars) else {
            panic!("valid config refused")
        };
        let mut program = Shadow {
            settings,
            cursor: 0,
            next: Instant::now(),
        };
        assert!(program.configure(&cfg).is_ok());
        cfg.env = "factors_other".into();
        assert!(program.configure(&cfg).is_err());
        cfg.env.clone_from(&program.settings.env);
        cfg.math_kinds.insert(math::MathKind::Pca);
        assert!(program.configure(&cfg).is_err());
    }

    #[test]
    fn incomplete_or_empty_scope_is_refused() {
        for key in [
            "POLIS_FACTORS_CONVERSATIONS",
            "POLIS_FACTORS_MATH_ENV",
            "POLIS_FACTORS_QUEUE_ENV",
            "POLIS_FACTORS_TEST_DATABASE_URL",
        ] {
            assert!(with_setting(key, None).is_err(), "{key}");
        }
        for (key, value) in [
            ("POLIS_FACTORS_CONVERSATIONS", " , "),
            ("POLIS_FACTORS_CONVERSATIONS", "0"),
            ("POLIS_FACTORS_CONVERSATIONS", "1,1"),
            ("POLIS_FACTORS_CONVERSATIONS", "invalid"),
            ("POLIS_FACTORS_MATH_ENV", " "),
        ] {
            assert!(with_setting(key, Some(value)).is_err(), "{key}={value}");
        }
    }

    #[test]
    fn namespace_needs_a_prefix_suffix_and_exclusive_use() {
        for (key, value) in [
            ("POLIS_FACTORS_QUEUE_ENV", "other_test"),
            ("POLIS_FACTORS_QUEUE_ENV", "factors_"),
            ("POLIS_FACTORS_QUEUE_ENV", "factors_test "),
            ("QUEUE_ENV", "factors_test"),
            ("POLIS_MATH_QUEUE_ENV", " factors_test "),
            ("POLIS_JOBS_ROUTING_SHADOW_ENV", "factors_test"),
        ] {
            let Err(error) = with_setting(key, Some(value)) else {
                panic!("accepted {key}={value}");
            };
            assert_eq!(error.to_string(), "factor_queue_isolation");
        }
    }

    #[test]
    fn non_loopback_is_refused_before_connecting() {
        use polis_queue_adapter::jobs::transport::Connector;
        for host in ["localhost", "192.0.2.1", "[2001:db8::1]"] {
            let url = format!("postgresql://test@{host}:25432/test");
            let Ok(Some((cfg, _))) = with_setting("POLIS_FACTORS_TEST_DATABASE_URL", Some(&url))
            else {
                panic!("expected transport validation at startup");
            };
            let Err(error) = Connector::new(&cfg) else {
                panic!("accepted {host}");
            };
            assert!(error.to_string().contains("loopback transport"));
        }
    }
}
