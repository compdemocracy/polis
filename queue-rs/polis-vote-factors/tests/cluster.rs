//! Inventory the disposable queue test cluster between the two database suites.
#![cfg(feature = "jobs-integration")]

#[path = "../../tests/support/timing.rs"]
mod timing;

use anyhow::{Context, Result, ensure};
use postgres::{Config, NoTls, config::Host};
use serde_json::Value;

// Query IDs may be disabled. Also identify active commands by a digest
// of the visible SQL prefix without printing SQL, parameters or credentials.
const INVENTORY: &str = r"
SELECT json_build_object(
    'observed_at', now(),
    'databases', (SELECT json_agg(datname ORDER BY datname) FROM pg_database),
    'roles', (SELECT json_agg(rolname ORDER BY rolname) FROM pg_roles),
    'connections', (SELECT json_agg(c ORDER BY pid) FROM (
        SELECT pid, pid = pg_backend_pid() AS probe, datname, usename, backend_type,
               state, xact_start, wait_event_type, wait_event, pg_blocking_pids(pid) AS blocked_by,
               CASE WHEN state = 'active' THEN query_start END AS query_start,
               CASE WHEN state = 'active' THEN query_id END AS query_id,
               CASE WHEN state = 'active' THEN
                 encode(sha256(convert_to(query, 'UTF8')), 'hex') END AS sql_sha256,
               CASE WHEN state = 'active' THEN coalesce(upper(substring(query FROM
                   '(?i)^[[:space:]]*(SELECT|INSERT|UPDATE|DELETE|WITH|CREATE|ALTER|DROP|EXPLAIN|COPY|SET|FETCH|LOCK|VACUUM|ANALYZE|BEGIN|COMMIT|ROLLBACK)\M'
               )), 'other') END AS command
        FROM pg_stat_activity
        WHERE backend_type = 'client backend' OR state = 'active'
    ) c)
)";

#[test]
fn queue_test_cluster_inventory() -> Result<()> {
    let _timer = timing::start();
    let mut config = std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
        .ok()
        .and_then(|url| url.parse::<Config>().ok())
        .context("expected the disposable queue database URL")?;
    ensure!(
        matches!(config.get_hosts(), [Host::Tcp(host)] if host == "127.0.0.1")
            && config.get_hostaddrs().is_empty()
            && matches!(config.get_ports(), [port] if *port != 5432),
        "expected a disposable PostgreSQL port on loopback"
    );
    let mut client = config
        .options("-c default_transaction_read_only=on -c statement_timeout=5s")
        .connect(NoTls)?;
    let snapshot: Value = client.query_one(INVENTORY, &[])?.try_get(0)?;
    let probe = snapshot["connections"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["probe"] == true))
        .context("inventory connection missing")?;
    for (list, field) in [("databases", "datname"), ("roles", "usename")] {
        ensure!(
            snapshot[list]
                .as_array()
                .is_some_and(|values| values.contains(&probe[field])),
            "missing inventory entry in {list}"
        );
    }
    ensure!(probe["command"] == "SELECT" && probe["state"] == "active");
    ensure!(
        probe["sql_sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64)
    );
    ensure!(!snapshot.to_string().contains("pg_backend_pid()"));
    println!("queue test cluster {snapshot}");
    Ok(())
}
