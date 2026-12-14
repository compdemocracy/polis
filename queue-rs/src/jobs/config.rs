//! Environment → `Config`, with validation and redaction (build spec §1.2).
//! An invalid combination refuses to start with one line and exit code 2.
use super::math::MathKind;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    path::PathBuf,
    time::Duration,
};

/// The stages of class `delphi`, which `polis-queue/2` admits (000023
/// `polis_queue_jobs_stage_check`).
pub const KNOWN_STAGES: [&str; 2] = ["delphi_full_pipeline", "delphi_narrative"];
/// The stages of class `large`, which `polis-queue/3` admits (000024).
pub const GRAPH_STAGES: [&str; 4] = [
    "graph_embed",
    "graph_cluster",
    "graph_topics",
    "graph_narrative",
];
pub const LARGE_STAGES: [&str; 1] = ["math_rebuild"];
/// The one stage of class `math_compute` (000051): the math worker's jobs.
pub const MATH_STAGES: [&str; 1] = ["math_compute"];
/// The math worker waits this many times as long as its database work took:
/// with 3, it is on the database at most a quarter of the time.
pub const MATH_PACE_DEFAULT: u64 = 3;
/// How often a math worker with nothing to do asks what is due.
pub const MATH_POLL_DEFAULT_SECONDS: u64 = 30;
/// The longest one math step may run, for a kind that
/// `POLIS_JOBS_MATH_STEP_MAX_SECONDS` does not name.
pub const MATH_STEP_MAX_DEFAULT: Duration = Duration::from_secs(900);

/// Largest explicit count accepted by `POLIS_JOBS_MATH_KEEP_RESULTS`.
pub const MATH_KEEP_RESULTS_MAX: usize = 100;

/// Stored math results kept per conversation per math kind
/// (`POLIS_JOBS_MATH_KEEP_RESULTS`).
///
/// Removal ships OFF by default: unset, empty (`""`), and explicit `"all"` all
/// select [`KeepResults::All`] (zero cleanup SQL). Removal runs only when an
/// operator deliberately sets a canonical decimal count `"1"`..`"100"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepResults {
    /// Keep every stored result and run zero cleanup SQL (default: unset, `""`, or `"all"`).
    All,
    /// Keep the newest `N` results (`1..=100`, deliberate opt-in only).
    Newest(NonZeroUsize),
}

impl KeepResults {
    /// Default retention setting (`All` — removal off) when
    /// `POLIS_JOBS_MATH_KEEP_RESULTS` is unset or empty.
    pub const DEFAULT: Self = Self::All;

    /// Strict parser for `POLIS_JOBS_MATH_KEEP_RESULTS`: unset, empty, and
    /// `"all"` all disable cleanup (`All`, zero cleanup SQL); canonical decimal
    /// `"1"`..`"100"` keeps `N`; every other value (including whitespace,
    /// leading zeros, signs, `0`, or values above `100`) is refused.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw {
            None | Some("") | Some("all") => Ok(Self::All),
            Some(s) => {
                let parsed = s
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=MATH_KEEP_RESULTS_MAX).contains(n) && s == n.to_string())
                    .and_then(NonZeroUsize::new);
                match parsed {
                    Some(n) => Ok(Self::Newest(n)),
                    None => Err(format!(
                        "POLIS_JOBS_MATH_KEEP_RESULTS must be empty, 'all', or an integer 1..={MATH_KEEP_RESULTS_MAX}"
                    )),
                }
            }
        }
    }
}

impl std::fmt::Display for KeepResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Newest(n) => write!(f, "{n}"),
        }
    }
}

/// The worker class the daemon claims as (`POLIS_JOBS_WORKER_CLASS`). Each
/// class has its own closed stage list and the contracts it may run on:
/// `delphi` runs on `/2` or `/3` (its stages and RPCs are the same under
/// both), `large` exists only from `/3`. `math_compute` (000051) is the
/// math worker (`jobs::math`): it is never a default, it is chosen only by
/// naming it, and it starts only with `POLIS_JOBS_MATH_WORKER=1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerClass {
    Delphi,
    Large,
    MathCompute,
}

impl WorkerClass {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "delphi" => Some(Self::Delphi),
            "large" => Some(Self::Large),
            "math_compute" => Some(Self::MathCompute),
            _ => None,
        }
    }

    /// The value `pq_claim` and `pq_reap` take.
    pub fn name(self) -> &'static str {
        match self {
            Self::Delphi => "delphi",
            Self::Large => "large",
            Self::MathCompute => "math_compute",
        }
    }

    /// The stages a worker of this class may admit.
    pub fn stages(self) -> &'static [&'static str] {
        match self {
            Self::Delphi => &KNOWN_STAGES,
            Self::Large => &LARGE_STAGES,
            Self::MathCompute => &MATH_STAGES,
        }
    }

    /// The installed contracts (`polis_queue_install.contract_version`) a
    /// worker of this class may start on.
    pub fn contracts(self) -> &'static [&'static str] {
        match self {
            Self::Delphi => &["polis-queue/2", "polis-queue/3", "polis-queue/5"],
            Self::Large => &["polis-queue/3", "polis-queue/5"],
            // 000051 is on a /5 database; the math mode also checks that
            // its own objects exist before it claims.
            Self::MathCompute => &["polis-queue/5"],
        }
    }

    pub fn admits_contract(self, installed: &str) -> bool {
        self.contracts().contains(&installed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportKind {
    /// Verify-full TLS against a pinned CA file and an exact host allowlist.
    Tls {
        ca_file: PathBuf,
        host_allowlist: Vec<String>,
    },
    /// Unix socket (peer auth). Refused unless `POLIS_JOBS_TRANSPORT=local`.
    Local,
    /// NoTls to a literal loopback IP only (dev/test).
    Loopback,
}

impl TransportKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Tls { .. } => "tls",
            Self::Local => "local",
            Self::Loopback => "loopback",
        }
    }
}

/// Opt-in routing weights head configuration attached only by
/// `polis-routing-jobs`. Absent (`None`) for every other worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingHeadsConfig {
    pub allowed_zids: Vec<i32>,
    pub allowed_chain_keys: Vec<String>,
    pub code_digest: String,
    pub build_rank: i64,
    pub every_updates: i32,
    pub policy: super::math::routing_policy::RoutingHeadPolicy,
    pub require_dedicated_env: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub dsn: String,
    pub env: String,
    pub transport: TransportKind,
    pub password_file: Option<PathBuf>,
    pub worker_class: WorkerClass,
    pub stages: BTreeSet<String>,
    /// The kinds a `math_compute` worker claims (`POLIS_JOBS_MATH_KINDS`,
    /// required for that class, refused for every other). Empty otherwise.
    pub math_kinds: BTreeSet<MathKind>,
    /// The longest a math step of each named kind may run
    /// (`POLIS_JOBS_MATH_STEP_MAX_SECONDS`, `kind=seconds` pairs, only for
    /// class `math_compute`); a kind not named has `MATH_STEP_MAX_DEFAULT`.
    pub math_step_max: BTreeMap<MathKind, Duration>,
    /// How many times as long as its own database work took the math worker
    /// waits after it (`POLIS_JOBS_DATABASE_PACE`, `jobs::math::pace`). Read by
    /// class `math_compute` only.
    pub math_pace: u32,
    /// Stored math results kept per conversation per math kind
    /// (`POLIS_JOBS_MATH_KEEP_RESULTS`). Read and validated by class
    /// `math_compute`; `KeepResults::All` runs zero cleanup SQL.
    pub math_keep_results: KeepResults,
    /// One switch, default off: when on, comment embeddings are written to and
    /// read from the per-row `delphi_comment_embeddings` table instead of the
    /// `Delphi_CommentEmbeddings` result family. Shared with the Delphi Python
    /// side under the same variable name so one setting moves both. Off is
    /// today's behaviour unchanged.
    pub embeddings_table: bool,
    /// One switch, default off (`POLIS_JOBS_INPUT_BUNDLE=1`): before a
    /// full-pipeline child starts, the daemon reads the rows its stages read
    /// and writes them as the input bundle (`jobs::inputs`), and the frame
    /// names it in `inputs.bundle`. Holds the database setting the rows are
    /// read with: the child's own `DATABASE_URL`. Off, the frame is today's.
    pub input_bundle_dsn: Option<String>,
    /// One switch, default off (`POLIS_JOBS_EMBEDDINGS_REUSE=1`), effective
    /// only with `embeddings_table` and the input bundle: the bundle of a
    /// full-pipeline child also carries the stored embeddings of its
    /// conversation and model (`jobs::reuse`), named in `inputs.embeddings`.
    /// Off, or without either of the other two, the frame is today's.
    pub embeddings_reuse: bool,
    pub lease_seconds: u32,
    pub heartbeat_seconds: u32,
    pub child_timeout: Duration,
    pub max_attempts: u32,
    pub poll: Duration,
    pub log_max_lines: u64,
    pub log_max_bytes: u64,
    pub log_batch_lines: usize,
    pub log_batch_interval: Duration,
    pub concurrency: usize,
    pub app_path: PathBuf,
    pub python: String,
    pub readiness: Duration,
    pub identity: String,
    pub journal_dir: PathBuf,
    pub journal_host_file: Option<PathBuf>,
    pub work_dir: PathBuf,
    pub shutdown_grace: Duration,
    pub kill_grace: Duration,
    pub reap_interval: Duration,
    pub boot_id: String,
    /// Opt-in routing weights head scope (`None` outside `polis-routing-jobs`).
    pub routing_heads: Option<RoutingHeadsConfig>,
    pub container_id: String,
}

#[derive(Debug)]
pub enum Load {
    /// `POLIS_JOBS_ENABLED` is not `1`: exit 0 immediately.
    Disabled,
    Ready(Box<Config>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "polis_jobs config refused: {}", self.0)
    }
}

fn err<T>(message: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(message.into()))
}

fn number<F: Fn(&str) -> Option<String>>(
    get: &F,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    let Some(raw) = get(key) else {
        return Ok(default);
    };
    match raw.trim().parse::<u64>() {
        Ok(v) if (min..=max).contains(&v) => Ok(v),
        _ => err(format!("{key} must be an integer in {min}..={max}")),
    }
}

/// Load from a key lookup (the process environment in production, a map in tests).
pub fn load<F: Fn(&str) -> Option<String>>(get: F) -> Result<Load, ConfigError> {
    if get("POLIS_JOBS_ENABLED").as_deref() != Some("1") {
        return Ok(Load::Disabled);
    }
    let dsn = match get("QUEUE_DATABASE_URL") {
        Some(v) if !v.trim().is_empty() => v,
        _ => return err("QUEUE_DATABASE_URL is required"),
    };
    let env = get("QUEUE_ENV").unwrap_or_default();
    if env.is_empty()
        || env.len() > 64
        || !env
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return err("QUEUE_ENV must be 1-64 characters of [a-z0-9_-]");
    }
    let transport = match get("POLIS_JOBS_TRANSPORT").as_deref().unwrap_or("tls") {
        "tls" => {
            let Some(ca) = get("POLIS_JOBS_CA_FILE").filter(|s| !s.is_empty()) else {
                return err("tls transport requires POLIS_JOBS_CA_FILE");
            };
            let hosts: Vec<String> = get("POLIS_JOBS_HOST_ALLOWLIST")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if hosts.is_empty() {
                return err("tls transport requires POLIS_JOBS_HOST_ALLOWLIST");
            }
            TransportKind::Tls {
                ca_file: PathBuf::from(ca),
                host_allowlist: hosts,
            }
        }
        "local" => TransportKind::Local,
        "loopback" => TransportKind::Loopback,
        _ => return err("POLIS_JOBS_TRANSPORT must be tls, local or loopback"),
    };
    let worker_class = get("POLIS_JOBS_WORKER_CLASS").unwrap_or_else(|| "delphi".into());
    let Some(worker_class) = WorkerClass::parse(&worker_class) else {
        return err("POLIS_JOBS_WORKER_CLASS must be delphi, large or math_compute");
    };
    // The math worker's one switch. Only the exact string "1" turns it on;
    // without it a math_compute worker does not start (exit 0, as when
    // POLIS_JOBS_ENABLED is off), and with it every other class is refused.
    let math_switch = get("POLIS_JOBS_MATH_WORKER").as_deref() == Some("1");
    if worker_class == WorkerClass::MathCompute && !math_switch {
        return Ok(Load::Disabled);
    }
    if worker_class != WorkerClass::MathCompute && math_switch {
        return err("POLIS_JOBS_MATH_WORKER=1 needs POLIS_JOBS_WORKER_CLASS=math_compute");
    }
    let math_kinds = match (worker_class, get("POLIS_JOBS_MATH_KINDS")) {
        (WorkerClass::MathCompute, Some(list)) => {
            let mut kinds = BTreeSet::new();
            for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let Some(kind) = MathKind::parse(name) else {
                    return err(format!(
                        "POLIS_JOBS_MATH_KINDS names an unknown kind; the kinds are {}",
                        MathKind::names()
                    ));
                };
                kinds.insert(kind);
            }
            if kinds.is_empty() {
                return err("POLIS_JOBS_MATH_KINDS must name at least one kind");
            }
            kinds
        }
        (WorkerClass::MathCompute, None) => {
            return err(format!(
                "class math_compute requires POLIS_JOBS_MATH_KINDS (a list of {})",
                MathKind::names()
            ));
        }
        (_, Some(list)) if !list.trim().is_empty() => {
            return err("POLIS_JOBS_MATH_KINDS is only for class math_compute");
        }
        _ => BTreeSet::new(),
    };
    let mut math_step_max = BTreeMap::new();
    if let Some(list) = get("POLIS_JOBS_MATH_STEP_MAX_SECONDS").filter(|s| !s.trim().is_empty()) {
        if worker_class != WorkerClass::MathCompute {
            return err("POLIS_JOBS_MATH_STEP_MAX_SECONDS is only for class math_compute");
        }
        for pair in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let parsed = pair.split_once('=').and_then(|(name, seconds)| {
                let kind = MathKind::parse(name.trim())?;
                let seconds = seconds.trim().parse::<u64>().ok()?;
                (1..=86_400).contains(&seconds).then_some((kind, seconds))
            });
            let Some((kind, seconds)) = parsed else {
                return err(format!(
                    "POLIS_JOBS_MATH_STEP_MAX_SECONDS must be kind=seconds pairs (1..=86400) of {}",
                    MathKind::names()
                ));
            };
            if math_step_max
                .insert(kind, Duration::from_secs(seconds))
                .is_some()
            {
                return err("POLIS_JOBS_MATH_STEP_MAX_SECONDS names a kind twice");
            }
        }
    }
    let stages: BTreeSet<String> = get("POLIS_JOBS_STAGES")
        .unwrap_or_else(|| worker_class.stages().join(","))
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if stages.is_empty()
        || stages.iter().any(|s| {
            !worker_class.stages().contains(&s.as_str())
                && !(GRAPH_STAGES.contains(&s.as_str())
                    && (worker_class == WorkerClass::Delphi
                        || (worker_class == WorkerClass::Large && s == "graph_cluster")))
        })
    {
        return err(format!(
            "POLIS_JOBS_STAGES must be a non-empty subset of {} (the stages of class {})",
            worker_class.stages().join(","),
            worker_class.name()
        ));
    }
    if stages.iter().any(|s| s.starts_with("graph_"))
        && stages.iter().any(|s| !s.starts_with("graph_"))
    {
        return err("graph and legacy stages require separate workers");
    }
    let lease = number(&get, "POLIS_JOBS_LEASE_SECONDS", 120, 10, 900)?;
    let heartbeat = number(&get, "POLIS_JOBS_HEARTBEAT_SECONDS", 30, 1, 900)?;
    if heartbeat * 3 >= lease {
        return err("POLIS_JOBS_HEARTBEAT_SECONDS must be less than lease/3");
    }
    let child_timeout = number(
        &get,
        "POLIS_JOBS_CHILD_TIMEOUT_SECONDS",
        14400,
        1,
        7 * 86400,
    )?;
    let max_attempts = number(&get, "POLIS_JOBS_MAX_ATTEMPTS", 3, 1, 100)?;
    let (idle, pace, math_keep_results) = match worker_class {
        // Compose passes an empty pace when it is not set: the default.
        WorkerClass::MathCompute => {
            let keep = KeepResults::parse(get("POLIS_JOBS_MATH_KEEP_RESULTS").as_deref())
                .map_err(|msg| ConfigError(format!("polis_jobs config refused: {msg}")))?;
            (
                MATH_POLL_DEFAULT_SECONDS,
                number(
                    &|k: &str| get(k).filter(|v| !v.trim().is_empty()),
                    "POLIS_JOBS_DATABASE_PACE",
                    MATH_PACE_DEFAULT,
                    1,
                    1000,
                )?,
                keep,
            )
        }
        _ => (5, MATH_PACE_DEFAULT, KeepResults::All),
    };
    let poll = number(&get, "POLIS_JOBS_POLL_SECONDS", idle, 1, 3600)?;
    let log_max_lines = number(&get, "POLIS_JOBS_LOG_MAX_LINES", 20000, 1, 100_000_000)?;
    let log_max_bytes = number(&get, "POLIS_JOBS_LOG_MAX_BYTES", 8_388_608, 1024, 1 << 34)?;
    let log_batch = number(&get, "POLIS_JOBS_LOG_BATCH", 50, 1, 10_000)?;
    let log_batch_ms = number(&get, "POLIS_JOBS_LOG_BATCH_MS", 2000, 10, 600_000)?;
    let concurrency = number(&get, "POLIS_JOBS_CONCURRENCY", 1, 1, 64)?;
    let readiness = number(&get, "POLIS_JOBS_READINESS_SECONDS", 60, 1, 86400)?;
    let shutdown_grace = number(&get, "POLIS_JOBS_SHUTDOWN_GRACE_SECONDS", 30, 0, 3600)?;
    let kill_grace = number(&get, "POLIS_JOBS_KILL_GRACE_SECONDS", 10, 0, 3600)?;
    let reap = number(&get, "POLIS_JOBS_REAP_SECONDS", lease, 1, 3600)?;
    let journal_dir = PathBuf::from(
        get("POLIS_JOBS_JOURNAL_DIR").unwrap_or_else(|| "/var/lib/polis-jobs/journal".into()),
    );
    let work_dir = PathBuf::from(get("POLIS_JOBS_WORK_DIR").unwrap_or_else(|| {
        std::env::temp_dir()
            .join("polis-jobs")
            .to_string_lossy()
            .into_owned()
    }));
    let identity = get("POLIS_JOBS_IDENTITY")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}:{}", hostname(), std::process::id()));
    let boot_id = get("POLIS_JOBS_BOOT_ID")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(read_boot_id);
    let container_id = get("POLIS_JOBS_CONTAINER_ID")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(hostname);
    // One flag, default off, shared by the daemon and Delphi's Python. Only the
    // exact string "1" turns it on; anything else (unset, "0", "true", "") is off.
    let embeddings_table = get("DELPHI_EMBEDDINGS_TABLE").as_deref() == Some("1");
    // Same rule: only "1" turns the input bundle on. The rows are read from the
    // database the child itself would read, so the switch needs DATABASE_URL.
    let input_bundle_dsn = if get("POLIS_JOBS_INPUT_BUNDLE").as_deref() == Some("1") {
        match get("DATABASE_URL").filter(|s| !s.is_empty()) {
            Some(dsn) => Some(dsn),
            None => return err("POLIS_JOBS_INPUT_BUNDLE=1 needs DATABASE_URL"),
        }
    } else {
        None
    };
    // Same rule: only "1". Inert unless the table and the bundle are on too.
    let embeddings_reuse = get("POLIS_JOBS_EMBEDDINGS_REUSE").as_deref() == Some("1");
    Ok(Load::Ready(Box::new(Config {
        dsn,
        env,
        transport,
        password_file: get("POLIS_JOBS_PASSWORD_FILE")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        worker_class,
        stages,
        math_kinds,
        math_step_max,
        math_pace: pace as u32,
        math_keep_results,
        embeddings_table,
        input_bundle_dsn,
        embeddings_reuse,
        lease_seconds: lease as u32,
        heartbeat_seconds: heartbeat as u32,
        child_timeout: Duration::from_secs(child_timeout),
        max_attempts: max_attempts as u32,
        poll: Duration::from_secs(poll),
        log_max_lines,
        log_max_bytes,
        log_batch_lines: log_batch as usize,
        log_batch_interval: Duration::from_millis(log_batch_ms),
        concurrency: concurrency as usize,
        app_path: PathBuf::from(get("DELPHI_APP_PATH").unwrap_or_else(|| "/app".into())),
        python: get("POLIS_JOBS_PYTHON").unwrap_or_else(|| "python".into()),
        readiness: Duration::from_secs(readiness),
        identity,
        journal_dir,
        work_dir,
        shutdown_grace: Duration::from_secs(shutdown_grace),
        kill_grace: Duration::from_secs(kill_grace),
        reap_interval: Duration::from_secs(reap),
        boot_id,
        routing_heads: None,
        container_id,
        journal_host_file: get("POLIS_JOBS_JOURNAL_HOST_FILE")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
    })))
}

impl Config {
    /// The longest a math step of this kind may run.
    pub fn math_step_max(&self, kind: MathKind) -> Duration {
        self.math_step_max
            .get(&kind)
            .copied()
            .unwrap_or(MATH_STEP_MAX_DEFAULT)
    }

    /// The DSN with any password removed, for logs.
    pub fn redacted_dsn(&self) -> String {
        redact(&self.dsn)
    }
}

/// Only host(s), port(s), database and user, parsed by the driver; no
/// password form (URL userinfo, `?password=`, quoted key/value) can leak.
pub fn redact(dsn: &str) -> String {
    let Ok(c) = dsn.parse::<postgres::Config>() else {
        return "<unparseable DSN>".into();
    };
    let hosts = c
        .get_hosts()
        .iter()
        .map(|h| match h {
            postgres::config::Host::Tcp(s) => s.clone(),
            #[cfg(unix)]
            postgres::config::Host::Unix(p) => p.display().to_string(),
        })
        .collect::<Vec<_>>()
        .join(",");
    let ports = c
        .get_ports()
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "host={hosts} port={} dbname={} user={}",
        if ports.is_empty() { "-".into() } else { ports },
        c.get_dbname().unwrap_or("-"),
        c.get_user().unwrap_or("-")
    )
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buf is valid for its length; gethostname NUL-terminates on success.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return "unknown-host".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn read_boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown-boot".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn with(pairs: &[(&str, &str)]) -> Result<Load, ConfigError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        load(|k| map.get(k).cloned())
    }

    fn ready(pairs: &[(&str, &str)]) -> Config {
        match with(pairs) {
            Ok(Load::Ready(c)) => *c,
            other => panic!("expected ready config, got {other:?}"),
        }
    }

    const BASE: [(&str, &str); 4] = [
        ("POLIS_JOBS_ENABLED", "1"),
        ("QUEUE_DATABASE_URL", "postgresql://jobs@127.0.0.1:5432/db"),
        ("QUEUE_ENV", "dev"),
        ("POLIS_JOBS_TRANSPORT", "loopback"),
    ];

    #[test]
    fn disabled_unless_exactly_one() {
        for value in [None, Some("0"), Some("true"), Some("yes"), Some("")] {
            let mut pairs = vec![];
            if let Some(v) = value {
                pairs.push(("POLIS_JOBS_ENABLED", v));
            }
            assert!(matches!(with(&pairs), Ok(Load::Disabled)), "{value:?}");
        }
    }

    #[test]
    fn defaults_match_the_spec_table() {
        let c = ready(&BASE);
        assert_eq!(c.lease_seconds, 120);
        assert_eq!(c.heartbeat_seconds, 30);
        assert_eq!(c.child_timeout, Duration::from_secs(14400));
        assert_eq!(c.max_attempts, 3);
        assert_eq!(c.poll, Duration::from_secs(5));
        assert_eq!((c.log_max_lines, c.log_max_bytes), (20000, 8_388_608));
        assert_eq!(c.log_batch_lines, 50);
        assert_eq!(c.log_batch_interval, Duration::from_secs(2));
        assert_eq!(c.concurrency, 1);
        assert_eq!(c.worker_class, WorkerClass::Delphi);
        assert!(!c.embeddings_table, "embeddings table flag defaults off");
        assert_eq!(c.app_path, PathBuf::from("/app"));
        assert_eq!(c.python, "python");
        assert_eq!(c.readiness, Duration::from_secs(60));
        assert_eq!(c.journal_dir, PathBuf::from("/var/lib/polis-jobs/journal"));
        assert_eq!(c.shutdown_grace, Duration::from_secs(30));
        assert_eq!(c.kill_grace, Duration::from_secs(10));
        assert_eq!(c.reap_interval, Duration::from_secs(120));
        assert_eq!(
            c.stages.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["delphi_full_pipeline", "delphi_narrative"]
        );
    }

    #[test]
    fn input_bundle_is_off_unless_exactly_one_and_then_needs_database_url() {
        assert_eq!(ready(&BASE).input_bundle_dsn, None, "off by default");
        for value in ["0", "true", ""] {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_INPUT_BUNDLE", value));
            pairs.push(("DATABASE_URL", "postgresql://u@127.0.0.1:5/d"));
            assert_eq!(ready(&pairs).input_bundle_dsn, None, "{value:?}");
        }
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_INPUT_BUNDLE", "1"));
        pairs.push(("DATABASE_URL", "postgresql://u@127.0.0.1:5/d"));
        assert_eq!(
            ready(&pairs).input_bundle_dsn.as_deref(),
            Some("postgresql://u@127.0.0.1:5/d")
        );
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_INPUT_BUNDLE", "1"));
        assert!(with(&pairs).is_err(), "on without DATABASE_URL is refused");
    }

    #[test]
    fn embeddings_reuse_flag_is_off_unless_exactly_one() {
        assert!(!ready(&BASE).embeddings_reuse);
        for (value, on) in [("1", true), ("0", false), ("true", false), ("", false)] {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_EMBEDDINGS_REUSE", value));
            assert_eq!(ready(&pairs).embeddings_reuse, on, "{value:?}");
        }
    }

    #[test]
    fn embeddings_table_flag_is_off_unless_exactly_one() {
        assert!(!ready(&BASE).embeddings_table);
        for (value, on) in [("1", true), ("0", false), ("true", false), ("", false)] {
            let mut pairs = BASE.to_vec();
            pairs.push(("DELPHI_EMBEDDINGS_TABLE", value));
            assert_eq!(ready(&pairs).embeddings_table, on, "{value:?}");
        }
    }

    #[test]
    fn transport_defaults_to_tls_and_needs_ca_and_allowlist() {
        let base = &BASE[..3];
        assert_eq!(
            with(base).err().map(|e| e.0),
            Some("tls transport requires POLIS_JOBS_CA_FILE".into())
        );
        let mut pairs = base.to_vec();
        pairs.push(("POLIS_JOBS_CA_FILE", "/ca.pem"));
        assert!(with(&pairs).is_err());
        pairs.push(("POLIS_JOBS_HOST_ALLOWLIST", "db.internal, other"));
        let c = ready(&pairs);
        assert_eq!(
            c.transport,
            TransportKind::Tls {
                ca_file: "/ca.pem".into(),
                host_allowlist: vec!["db.internal".into(), "other".into()]
            }
        );
    }

    #[test]
    fn heartbeat_must_be_below_a_third_of_the_lease() {
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_LEASE_SECONDS", "90"));
        pairs.push(("POLIS_JOBS_HEARTBEAT_SECONDS", "30"));
        assert!(with(&pairs).is_err());
        pairs.pop();
        pairs.push(("POLIS_JOBS_HEARTBEAT_SECONDS", "29"));
        assert_eq!(ready(&pairs).heartbeat_seconds, 29);
    }

    #[test]
    fn lease_bounds_are_000019s() {
        for (lease, ok) in [("9", false), ("10", true), ("901", false), ("900", true)] {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_LEASE_SECONDS", lease));
            pairs.push(("POLIS_JOBS_HEARTBEAT_SECONDS", "3"));
            assert_eq!(with(&pairs).is_ok(), ok, "{lease}");
        }
    }

    #[test]
    fn unknown_stage_or_worker_class_refused() {
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_STAGES", "delphi_full_pipeline,embed"));
        assert!(with(&pairs).is_err());
        for class in ["noop", "", "Large", "delphi,large"] {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_WORKER_CLASS", class));
            assert!(with(&pairs).is_err(), "{class:?}");
        }
    }

    #[test]
    fn class_large_admits_only_the_rebuild_stage() {
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_WORKER_CLASS", "large"));
        let c = ready(&pairs);
        assert_eq!(c.worker_class, WorkerClass::Large);
        assert_eq!(c.worker_class.name(), "large");
        assert_eq!(
            c.stages.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["math_rebuild"]
        );
        // A class never admits another class's stage, in either direction.
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_WORKER_CLASS", "large"));
        pairs.push(("POLIS_JOBS_STAGES", "delphi_full_pipeline"));
        assert_eq!(
            with(&pairs).err().map(|e| e.0),
            Some("POLIS_JOBS_STAGES must be a non-empty subset of math_rebuild (the stages of class large)".into())
        );
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_STAGES", "math_rebuild"));
        assert!(with(&pairs).is_err(), "class delphi with the rebuild stage");
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_WORKER_CLASS", "large"));
        pairs.push(("POLIS_JOBS_STAGES", "math_rebuild,delphi_narrative"));
        assert!(with(&pairs).is_err());
    }

    #[test]
    fn the_large_class_needs_the_third_contract_and_delphi_runs_on_either() {
        assert!(WorkerClass::Large.admits_contract("polis-queue/3"));
        assert!(!WorkerClass::Large.admits_contract("polis-queue/2"));
        assert!(WorkerClass::Delphi.admits_contract("polis-queue/2"));
        assert!(WorkerClass::Delphi.admits_contract("polis-queue/3"));
        for class in [WorkerClass::Delphi, WorkerClass::Large] {
            assert!(!class.admits_contract("polis-queue/1"));
            assert!(!class.admits_contract(""));
            assert_eq!(WorkerClass::parse(class.name()), Some(class));
        }
    }

    #[test]
    fn class_math_compute_is_chosen_only_by_name_and_starts_only_with_its_switch() {
        // Never a default: the default class stays delphi.
        assert_eq!(ready(&BASE).worker_class, WorkerClass::Delphi);
        assert!(ready(&BASE).math_kinds.is_empty());
        // Named, but the switch is off (unset, "0", "true"): it does not start.
        for value in [None, Some("0"), Some("true"), Some("")] {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
            pairs.push(("POLIS_JOBS_MATH_KINDS", "math_pca"));
            if let Some(v) = value {
                pairs.push(("POLIS_JOBS_MATH_WORKER", v));
            }
            assert!(matches!(with(&pairs), Ok(Load::Disabled)), "{value:?}");
        }
        // Named and switched on.
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
        pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
        pairs.push(("POLIS_JOBS_MATH_KINDS", "math_kmeans, math_pca,math_pca"));
        let c = ready(&pairs);
        assert_eq!(c.worker_class, WorkerClass::MathCompute);
        assert_eq!(c.worker_class.name(), "math_compute");
        assert_eq!(
            c.math_kinds.iter().map(|k| k.name()).collect::<Vec<_>>(),
            vec!["math_pca", "math_kmeans"]
        );
        assert_eq!(
            c.stages.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["math_compute"]
        );
        assert!(WorkerClass::MathCompute.admits_contract("polis-queue/5"));
        assert!(!WorkerClass::MathCompute.admits_contract("polis-queue/3"));
        // The switch with another class is refused, not ignored.
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
        assert!(with(&pairs).is_err());
    }

    #[test]
    fn the_math_kinds_are_a_closed_list_and_only_for_the_math_class() {
        let math = |kinds: Option<&'static str>| {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
            pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
            if let Some(k) = kinds {
                pairs.push(("POLIS_JOBS_MATH_KINDS", k));
            }
            with(&pairs)
        };
        assert!(math(None).is_err(), "the kinds are required");
        for bad in [
            "",
            " , ",
            "math_foo",
            "math_pca,PCA",
            "math_compute",
            "graph_cluster",
        ] {
            assert!(math(Some(bad)).is_err(), "{bad:?}");
        }
        let all = "math_pca,math_kmeans,math_repness,routing_weights";
        match math(Some(all)) {
            Ok(Load::Ready(c)) => assert_eq!(c.math_kinds.len(), 4),
            other => panic!("{other:?}"),
        }
        // Another class never takes a kind list.
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_MATH_KINDS", "math_pca"));
        assert!(with(&pairs).is_err());
        // Nor does the math class take another class's stage.
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
        pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
        pairs.push(("POLIS_JOBS_MATH_KINDS", "math_pca"));
        for stages in ["graph_cluster", "delphi_full_pipeline", "math_rebuild"] {
            let mut p = pairs.clone();
            p.push(("POLIS_JOBS_STAGES", stages));
            assert!(with(&p).is_err(), "{stages}");
        }
    }

    #[test]
    fn an_idle_worker_asks_seldom() {
        let math = |more: &[(&str, &str)]| {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
            pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
            pairs.push(("POLIS_JOBS_MATH_KINDS", "math_pca"));
            let mut pairs: Vec<(&str, &str)> = pairs;
            pairs.extend_from_slice(more);
            with(&pairs)
        };
        let read = |more: &[(&str, &str)]| match math(more) {
            Ok(Load::Ready(c)) => (c.poll.as_secs(), c.math_pace),
            other => panic!("{other:?}"),
        };
        assert_eq!(read(&[]), (30, 3));
        // Compose's empty value is the default; nothing turns the wait off.
        assert_eq!(read(&[("POLIS_JOBS_DATABASE_PACE", "")]), (30, 3));
        assert_eq!(
            read(&[
                ("POLIS_JOBS_POLL_SECONDS", "7"),
                ("POLIS_JOBS_DATABASE_PACE", "9")
            ]),
            (7, 9)
        );
        for bad in ["0", "-1", "x", "1001"] {
            assert!(math(&[("POLIS_JOBS_DATABASE_PACE", bad)]).is_err(), "{bad}");
        }
        // Every other class keeps its own interval.
        assert_eq!(ready(&BASE).poll, Duration::from_secs(5));
    }

    #[test]
    fn a_math_step_has_a_maximum_per_kind_and_only_the_math_class_names_one() {
        let math = |max: Option<&'static str>| {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
            pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
            pairs.push(("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans"));
            if let Some(m) = max {
                pairs.push(("POLIS_JOBS_MATH_STEP_MAX_SECONDS", m));
            }
            with(&pairs)
        };
        let Ok(Load::Ready(c)) = math(None) else {
            panic!()
        };
        assert_eq!(c.math_step_max(MathKind::Pca), MATH_STEP_MAX_DEFAULT);
        let Ok(Load::Ready(c)) = math(Some("math_pca=2, math_repness=600")) else {
            panic!()
        };
        assert_eq!(c.math_step_max(MathKind::Pca), Duration::from_secs(2));
        assert_eq!(c.math_step_max(MathKind::Repness), Duration::from_secs(600));
        assert_eq!(c.math_step_max(MathKind::Kmeans), MATH_STEP_MAX_DEFAULT);
        for bad in [
            "math_pca",
            "math_pca=0",
            "math_pca=86401",
            "math_pca=x",
            "pca=5",
            "math_pca=5,math_pca=6",
        ] {
            assert!(math(Some(bad)).is_err(), "{bad:?}");
        }
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_MATH_STEP_MAX_SECONDS", "math_pca=5"));
        assert!(
            with(&pairs).is_err(),
            "only the math class names a step maximum"
        );
    }

    #[test]
    fn env_and_transport_values_are_closed() {
        let mut pairs = BASE.to_vec();
        pairs[2] = ("QUEUE_ENV", "Prod Env");
        assert!(with(&pairs).is_err());
        let mut pairs = BASE.to_vec();
        pairs[3] = ("POLIS_JOBS_TRANSPORT", "notls");
        assert!(with(&pairs).is_err());
        let mut pairs = BASE.to_vec();
        pairs[1] = ("QUEUE_DATABASE_URL", "");
        assert!(with(&pairs).is_err());
    }

    #[test]
    fn redaction_hides_passwords() {
        for dsn in [
            "postgresql://jobs:secret@db:5432/x",
            "postgresql://jobs@db:5432/x?password=secret",
            "postgresql://jobs:se%40cret@db:5432/x",
            "host=/run/pg user=jobs password='sec ret' dbname=x",
            "host=/run/pg user=jobs password=secret dbname=x",
        ] {
            let r = redact(dsn);
            assert!(!r.contains("sec"), "{dsn} -> {r}");
            assert!(r.contains("user=jobs") && r.contains("dbname=x"), "{r}");
        }
        assert_eq!(
            redact("postgresql://jobs:secret@db:5432/x"),
            "host=db port=5432 dbname=x user=jobs"
        );
        assert_eq!(redact("postgresql://u:p@[bad"), "<unparseable DSN>");
    }

    #[test]
    fn math_keep_results_defaults_to_all_accepts_range_and_refuses_invalid() {
        let math = |val: Option<&'static str>| {
            let mut pairs = BASE.to_vec();
            pairs.push(("POLIS_JOBS_WORKER_CLASS", "math_compute"));
            pairs.push(("POLIS_JOBS_MATH_WORKER", "1"));
            pairs.push(("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans,math_repness"));
            if let Some(v) = val {
                pairs.push(("POLIS_JOBS_MATH_KEEP_RESULTS", v));
            }
            with(&pairs)
        };
        let got = |val: Option<&'static str>| match math(val) {
            Ok(Load::Ready(c)) => c.math_keep_results,
            other => panic!("{val:?} -> {other:?}"),
        };
        assert_eq!(KeepResults::DEFAULT, KeepResults::All);
        assert_eq!(got(None), KeepResults::All);
        assert_eq!(got(Some("")), KeepResults::All);
        assert_eq!(got(Some("all")), KeepResults::All);
        let newest = |v: Option<&'static str>| match got(v) {
            KeepResults::Newest(n) => n.get(),
            KeepResults::All => panic!("expected Newest for {v:?}"),
        };
        assert_eq!(newest(Some("1")), 1);
        assert_eq!(newest(Some("7")), 7);
        assert_eq!(newest(Some("100")), 100);
        for bad in [
            "0", "-1", "101", "foo", " ", " 1", "1 ", " all", "all ", "ALL", "01", "+1", "	",
        ] {
            assert!(math(Some(bad)).is_err(), "expected refusal for {bad:?}");
        }
        // Non-math classes are unaffected by the shared env file.
        let mut pairs = BASE.to_vec();
        pairs.push(("POLIS_JOBS_MATH_KEEP_RESULTS", "1"));
        assert_eq!(ready(&pairs).math_keep_results, KeepResults::All);
    }
}
