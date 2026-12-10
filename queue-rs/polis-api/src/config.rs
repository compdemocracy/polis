//! Configuration, read once at startup. Anything the Node route reads from its
//! environment is read here under the same name, so one env file configures
//! both processes identically; the Rust-only settings are `POLIS_API_*`.

use anyhow::{Context, Result, bail};
use polis_queue_adapter::jobs::config::TransportKind;
use polis_queue_adapter::jobs::transport::Connector;
use postgres::config::{Config as PgConfig, Host, SslMode};
use std::{path::PathBuf, time::Duration};

/// The operator input behind a configuration failure. Public diagnostics can
/// use its name even when a lower-level error contains a supplied value.
#[derive(Debug)]
pub(crate) struct Setting(pub(crate) &'static str);

impl std::fmt::Display for Setting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Setting {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Diagnostics {
    Service,
    Writer,
}

impl Diagnostics {
    pub(crate) fn input(self, name: &'static str, error: anyhow::Error) -> anyhow::Error {
        match self {
            Self::Service => error,
            Self::Writer => Setting(name).into(),
        }
    }
}

pub struct Config {
    pub listen: String,
    /// `Config.mathEnv` (`MATH_ENV`). The served label and the row filter.
    pub math_env: String,
    /// `CACHE_MATH_RESULTS`: 300-entry caches when true or blank, else 1.
    pub cache_size: usize,
    /// Per-process PCA math and presentation cache capacities.
    pub pca_cache_size: usize,
    /// Shared budget for retained PCA math and presentation bodies.
    pub pca_cache_bytes: usize,
    pub dev_mode: bool,
    pub use_network_host: bool,
    pub production: bool,
    pub pool: crate::db::Limits,
}

/// The `boolean` package's `isTrue`, which the Node config uses.
pub fn is_true(value: Option<&str>) -> bool {
    matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "true" | "t" | "yes" | "y" | "on" | "1"
    )
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn pca_cache_size(cache: Option<&str>, capacity: Option<&str>) -> Result<usize> {
    let capacity = match capacity.filter(|v| !v.is_empty()) {
        Some(v) => v.parse::<usize>().context("POLIS_API_PCA_CACHE_ENTRIES")?,
        None => 300,
    };
    if capacity == 0 {
        bail!("POLIS_API_PCA_CACHE_ENTRIES must be positive");
    }
    Ok(if cache.is_none_or(str::is_empty) || is_true(cache) {
        capacity
    } else {
        1
    })
}

fn pca_cache_bytes(value: Option<&str>) -> Result<usize> {
    match value.filter(|v| !v.is_empty()) {
        None => Ok(crate::pca::DEFAULT_CACHE_BYTES),
        Some(v) => v.parse::<usize>().context("POLIS_API_PCA_CACHE_BYTES"),
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        // Node's Config.mathEnv has no default: unset, it matches no row and
        // labels every tag "undefined". Serving under a guessed label would
        // answer with another engine's rows, so the process refuses to start.
        let math_env =
            env("MATH_ENV").context("MATH_ENV is required (the Node server's math_env)")?;
        // P-038: with this flag Node routes parameter errors to a JSON error
        // handler instead of the default HTML one. This process implements the
        // default only, so it refuses to run where the flag would differ.
        if is_true(
            std::env::var("POLIS_REACHABLE_ERROR_HANDLER")
                .ok()
                .as_deref(),
        ) {
            bail!(
                "POLIS_REACHABLE_ERROR_HANDLER is set; polis-api implements only the default error path"
            );
        }
        let cache = std::env::var("CACHE_MATH_RESULTS").ok();
        let cache_size = if cache.as_deref().is_none_or(str::is_empty) || is_true(cache.as_deref())
        {
            300
        } else {
            1
        };
        let pca_cache_size = pca_cache_size(
            cache.as_deref(),
            env("POLIS_API_PCA_CACHE_ENTRIES").as_deref(),
        )?;
        let pool_size = match env("POLIS_API_DB_POOL") {
            Some(v) => v.parse().context("POLIS_API_DB_POOL")?,
            None => 8,
        };
        if !(1..=64).contains(&pool_size) {
            bail!("POLIS_API_DB_POOL must be 1..=64");
        }
        let millis = |var: &str, default: u64| -> Result<Duration> {
            Ok(Duration::from_millis(match env(var) {
                Some(v) => v.parse().with_context(|| var.to_string())?,
                None => default,
            }))
        };
        Ok(Self {
            listen: env("POLIS_API_LISTEN").unwrap_or_else(|| "127.0.0.1:5100".into()),
            math_env,
            cache_size,
            pca_cache_size,
            pca_cache_bytes: pca_cache_bytes(env("POLIS_API_PCA_CACHE_BYTES").as_deref())?,
            dev_mode: is_true(std::env::var("DEV_MODE").ok().as_deref()),
            use_network_host: is_true(std::env::var("USE_NETWORK_HOST").ok().as_deref()),
            production: std::env::var("NODE_ENV").ok().as_deref() == Some("production"),
            pool: crate::db::Limits {
                size: pool_size,
                // Short, so a busy or absent database turns into a 502 (and
                // Node's answer) quickly rather than a slow page.
                acquire_timeout: millis("POLIS_API_DB_ACQUIRE_TIMEOUT_MS", 2000)?,
                statement_timeout: millis("POLIS_API_DB_STATEMENT_TIMEOUT_MS", 3000)?,
                max_lifetime: millis("POLIS_API_DB_MAX_LIFETIME_MS", 300_000)?,
            },
        })
    }
}

/// How the process reaches Postgres. The first three are the shared rules of
/// this workspace's transport (`polis_queue_adapter::jobs::transport`):
/// verify-full TLS to allowlisted hosts, a Unix socket, or plain TCP to a
/// literal loopback address. `docker-internal` is plain TCP to named hosts
/// on a private container network (the dev and test compose stacks, whose
/// Postgres has no TLS); it is refused unless the hosts are listed.
pub fn db_connector() -> Result<Connector> {
    // Node reads this route through its read pool:
    // `READ_ONLY_DATABASE_URL || DATABASE_URL` (config.ts readOnlyDatabaseURL).
    let dsn = env("POLIS_API_DATABASE_URL")
        .or_else(|| env("READ_ONLY_DATABASE_URL"))
        .or_else(|| env("DATABASE_URL"))
        .context("POLIS_API_DATABASE_URL, READ_ONLY_DATABASE_URL or DATABASE_URL is required")?;
    connector_for_dsn(&dsn, "polis-api/1")
}

pub fn connector_for_dsn(dsn: &str, name: &str) -> Result<Connector> {
    Diagnostics::Service.connector(dsn, name)
}

impl Diagnostics {
    pub(crate) fn connector(self, dsn: &str, name: &str) -> Result<Connector> {
        let password_file = env("POLIS_API_DB_PASSWORD_FILE").map(PathBuf::from);
        connector(dsn, name, password_file, self)
    }
}

/// As `connector_for_dsn`, under the same transport settings, with the
/// password file given by the caller (absent: the DSN's own password, if
/// any) instead of the API's own `POLIS_API_DB_PASSWORD_FILE`. For a
/// connection that logs in as a login of its own.
pub fn connector_for_dsn_with_password(
    dsn: &str,
    name: &str,
    password_file: Option<PathBuf>,
) -> Result<Connector> {
    connector(dsn, name, password_file, Diagnostics::Service)
}

fn connector(
    dsn: &str,
    name: &str,
    password_file: Option<PathBuf>,
    diagnostics: Diagnostics,
) -> Result<Connector> {
    let list = |var: &str| -> Vec<String> {
        env(var)
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let kind = env("POLIS_API_DB_TRANSPORT").unwrap_or_else(|| "tls".into());
    let shared = match kind.as_str() {
        "tls" => TransportKind::Tls {
            ca_file: PathBuf::from(env("POLIS_API_DB_CA_FILE").ok_or_else(|| {
                diagnostics.input(
                    "POLIS_API_DB_CA_FILE",
                    anyhow::anyhow!("POLIS_API_DB_CA_FILE is required for tls"),
                )
            })?),
            host_allowlist: {
                let hosts = list("POLIS_API_DB_HOST_ALLOWLIST");
                if hosts.is_empty() {
                    return Err(diagnostics.input(
                        "POLIS_API_DB_HOST_ALLOWLIST",
                        anyhow::anyhow!("POLIS_API_DB_HOST_ALLOWLIST is required for tls"),
                    ));
                }
                hosts
            },
        },
        "local" => TransportKind::Local,
        "loopback" => TransportKind::Loopback,
        "docker-internal" => {
            let hosts = list("POLIS_API_DB_PLAIN_HOSTS");
            if hosts.is_empty() {
                return Err(diagnostics.input(
                    "POLIS_API_DB_PLAIN_HOSTS",
                    anyhow::anyhow!("POLIS_API_DB_PLAIN_HOSTS is required for docker-internal"),
                ));
            }
            return docker_internal(dsn, &hosts, password_file, name, diagnostics);
        }
        other => {
            return Err(diagnostics.input("POLIS_API_DB_TRANSPORT", anyhow::anyhow!(
                "POLIS_API_DB_TRANSPORT {other:?} is not tls, local, loopback or docker-internal"
            )));
        }
    };
    match diagnostics {
        Diagnostics::Service => Connector::from_parts(dsn, &shared, password_file.as_deref(), name),
        Diagnostics::Writer => {
            Connector::from_parts_with(dsn, &shared, password_file.as_deref(), name, |input, _| {
                use polis_queue_adapter::jobs::transport::Input;
                Setting(match input {
                    Input::Dsn => "POLIS_API_POST_VOTES_DATABASE_URL",
                    Input::Transport => "POLIS_API_DB_TRANSPORT",
                    Input::Hosts => "POLIS_API_DB_HOST_ALLOWLIST",
                    Input::PasswordFile => "POLIS_API_DB_PASSWORD_FILE",
                    Input::CaFile => "POLIS_API_DB_CA_FILE",
                })
                .into()
            })
        }
    }
}

fn docker_internal(
    dsn: &str,
    hosts: &[String],
    password_file: Option<PathBuf>,
    name: &str,
    diagnostics: Diagnostics,
) -> Result<Connector> {
    let login = "POLIS_API_POST_VOTES_DATABASE_URL";
    let mut config: PgConfig = dsn
        .parse()
        .context("unparseable DSN")
        .map_err(|e| diagnostics.input(login, e))?;
    if config.get_hosts().is_empty() || !config.get_hostaddrs().is_empty() {
        return Err(diagnostics.input(
            login,
            anyhow::anyhow!("docker-internal needs a host name and no hostaddr"),
        ));
    }
    for host in config.get_hosts() {
        match host {
            Host::Tcp(h) if hosts.iter().any(|allowed| allowed == h) => {}
            _ => {
                return Err(diagnostics.input(
                    "POLIS_API_DB_PLAIN_HOSTS",
                    anyhow::anyhow!("host not in POLIS_API_DB_PLAIN_HOSTS"),
                ));
            }
        }
    }
    if let Some(path) = password_file {
        let bytes = std::fs::read(&path)
            .context("unreadable password file")
            .map_err(|e| diagnostics.input("POLIS_API_DB_PASSWORD_FILE", e))?;
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(&bytes).to_vec();
        config.password(bytes);
    }
    config
        .ssl_mode(SslMode::Disable)
        .connect_timeout(Duration::from_secs(10))
        .application_name(name);
    Ok(Connector::Plain(Box::new(config)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pca_byte_budget_defaults_overrides_and_invalid_values() {
        assert_eq!(pca_cache_bytes(None).unwrap(), 192 * 1024 * 1024);
        assert_eq!(pca_cache_bytes(Some("")).unwrap(), 192 * 1024 * 1024);
        assert_eq!(pca_cache_bytes(Some("0")).unwrap(), 0);
        assert_eq!(pca_cache_bytes(Some("1024")).unwrap(), 1024);
        // Deployment memory limits are external; an explicit larger budget is accepted.
        assert_eq!(
            pca_cache_bytes(Some("1073741824")).unwrap(),
            1024 * 1024 * 1024
        );
        for invalid in ["-1", "1.5", "abc", "18446744073709551616"] {
            assert!(pca_cache_bytes(Some(invalid)).is_err());
        }
    }

    #[test]
    fn pca_capacity_defaults_overrides_and_disabled_cache() {
        for cache in [None, Some(""), Some("true"), Some("yes")] {
            assert_eq!(pca_cache_size(cache, None).unwrap(), 300);
            assert_eq!(pca_cache_size(cache, Some("")).unwrap(), 300);
            assert_eq!(pca_cache_size(cache, Some("17")).unwrap(), 17);
            assert_eq!(pca_cache_size(cache, Some("1")).unwrap(), 1);
        }
        for cache in ["false", "0", "no"] {
            assert_eq!(pca_cache_size(Some(cache), None).unwrap(), 1);
            assert_eq!(pca_cache_size(Some(cache), Some("17")).unwrap(), 1);
        }
        for invalid in ["0", "-1", "1.5", "invalid", "18446744073709551616"] {
            assert!(pca_cache_size(None, Some(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn truthiness_matches_the_boolean_package() {
        for v in ["true", "TRUE", " yes ", "1", "on", "t", "y"] {
            assert!(is_true(Some(v)), "{v}");
        }
        for v in ["", "false", "0", "no", "2"] {
            assert!(!is_true(Some(v)), "{v}");
        }
        assert!(!is_true(None));
    }

    #[test]
    fn docker_internal_only_reaches_listed_hosts() {
        let hosts = vec!["postgres".to_string()];
        let connect = |dsn: &str| docker_internal(dsn, &hosts, None, "n", Diagnostics::Service);
        assert!(connect("postgres://u@postgres:5432/d").is_ok());
        assert!(connect("postgres://u@db.example:5432/d").is_err());
        assert!(connect("host=/tmp user=u").is_err());
        assert!(connect("host=postgres hostaddr=10.0.0.1 user=u").is_err());
    }
}
