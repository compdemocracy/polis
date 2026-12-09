use std::process::Command;

#[test]
fn startup_report_reader_checks_tls_with_its_own_password() -> std::io::Result<()> {
    check_reader(
        "check-topic-report-reader",
        "POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL",
    )
}

#[test]
fn startup_blocs_reader_checks_tls_with_its_own_password() -> std::io::Result<()> {
    check_reader("check-blocs-reader", "POLIS_API_DELPHI_BLOCS_DATABASE_URL")
}

fn check_reader(command: &str, setting: &str) -> std::io::Result<()> {
    let check = |host: &str, shadow: &str| {
        Command::new(env!("CARGO_BIN_EXE_polis-api"))
            .arg(command)
            .env_clear()
            .env("POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV", shadow)
            .env(setting, format!("postgres://published:test-only@{host}/db"))
            .env("POLIS_API_DB_TRANSPORT", "tls")
            .env("POLIS_API_DB_HOST_ALLOWLIST", "reader.invalid")
            .env(
                "POLIS_API_DB_CA_FILE",
                concat!(env!("CARGO_MANIFEST_DIR"), "/certs/rds-global-bundle.pem"),
            )
            .env("POLIS_API_DB_PASSWORD_FILE", "/unused-common-password")
            .output()
    };
    let valid = check("reader.invalid", "shadow-report")?;
    assert!(
        valid.status.success(),
        "{}",
        String::from_utf8_lossy(&valid.stderr)
    );
    for (host, shadow, reason) in [
        ("elsewhere.invalid", "shadow-report", "host not in"),
        ("reader.invalid", "", "shadow- env"),
    ] {
        let result = check(host, shadow)?;
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("test-only"));
    }
    Ok(())
}
