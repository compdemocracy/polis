//! DSN → connection factory (build spec §1.2, G13).
//!
//! * `tls`: verify-full TLS 1.2+ against the CA file only (built-in roots off),
//!   every host in the exact allowlist, no Unix socket and no `hostaddr`
//!   bypass. Same rules as `coordinator-rs/src/database.rs`.
//! * `local`: every host is a Unix socket directory; peer auth; no network.
//! * `loopback`: NoTls to literal loopback IPs only (`queue-rs` rule).
use super::config::{Config, TransportKind};
use anyhow::{Result, bail, ensure};
use native_tls::{Certificate, Protocol, TlsConnector};
use postgres::{
    Client, NoTls,
    config::{Config as PgConfig, Host, SslMode},
};
use postgres_native_tls::MakeTlsConnector;
use std::time::Duration;

pub enum Connector {
    Tls(Box<PgConfig>, TlsConnector),
    Plain(Box<PgConfig>),
}

#[derive(Clone, Copy, Debug)]
pub enum Input {
    Dsn,
    Transport,
    Hosts,
    PasswordFile,
    CaFile,
}

type Refusal = fn(Input, &'static str) -> anyhow::Error;

fn refuse(_: Input, reason: &'static str) -> anyhow::Error {
    anyhow::anyhow!("transport refused: {reason}")
}

pub fn parse(dsn: &str, kind: &TransportKind) -> Result<PgConfig> {
    parse_with(dsn, kind, refuse)
}

fn parse_with(dsn: &str, kind: &TransportKind, refuse: Refusal) -> Result<PgConfig> {
    let mut config: PgConfig = dsn
        .parse()
        .map_err(|_| refuse(Input::Dsn, "unparseable DSN"))?;
    ensure!(
        !config.get_hosts().is_empty(),
        refuse(Input::Dsn, "DSN names no host")
    );
    ensure!(
        config.get_hostaddrs().is_empty(),
        refuse(Input::Dsn, "hostaddr is not allowed")
    );
    match kind {
        TransportKind::Tls { host_allowlist, .. } => {
            for host in config.get_hosts() {
                match host {
                    Host::Tcp(name) if !name.is_empty() && host_allowlist.contains(name) => {}
                    Host::Tcp(_) => bail!(refuse(
                        Input::Hosts,
                        "host not in POLIS_JOBS_HOST_ALLOWLIST"
                    )),
                    #[cfg(unix)]
                    Host::Unix(_) => {
                        bail!(refuse(
                            Input::Transport,
                            "a Unix socket needs POLIS_JOBS_TRANSPORT=local"
                        ))
                    }
                }
            }
            config.ssl_mode(SslMode::Require);
        }
        TransportKind::Local => {
            for host in config.get_hosts() {
                match host {
                    #[cfg(unix)]
                    Host::Unix(path) if path.is_absolute() => {}
                    _ => bail!(refuse(
                        Input::Transport,
                        "local transport takes only absolute Unix socket directories"
                    )),
                }
            }
            config.ssl_mode(SslMode::Disable);
        }
        TransportKind::Loopback => {
            for host in config.get_hosts() {
                match host {
                    Host::Tcp(name)
                        if name
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|a| a.is_loopback()) => {}
                    _ => bail!(refuse(
                        Input::Transport,
                        "loopback transport takes only literal 127.0.0.1/::1; use tls for any other host"
                    )),
                }
            }
            config.ssl_mode(SslMode::Disable);
        }
    }
    config
        .connect_timeout(Duration::from_secs(10))
        .application_name("polis-jobs/1");
    Ok(config)
}

impl Connector {
    pub fn new(cfg: &Config) -> Result<Self> {
        Self::from_parts(
            &cfg.dsn,
            &cfg.transport,
            cfg.password_file.as_deref(),
            "polis-jobs/1",
        )
    }

    /// The same transport rules for another binary in this workspace (the
    /// `polis-api` route server), which has its own configuration names and
    /// reports itself under its own `application_name`.
    pub fn from_parts(
        dsn: &str,
        transport: &TransportKind,
        password_file: Option<&std::path::Path>,
        application_name: &str,
    ) -> Result<Self> {
        Self::from_parts_with(dsn, transport, password_file, application_name, refuse)
    }

    /// A caller with its own configuration names can format a refusal at its boundary.
    pub fn from_parts_with(
        dsn: &str,
        transport: &TransportKind,
        password_file: Option<&std::path::Path>,
        application_name: &str,
        refuse: Refusal,
    ) -> Result<Self> {
        let mut config = parse_with(dsn, transport, refuse)?;
        config.application_name(application_name);
        if let Some(path) = password_file {
            ensure!(
                config.get_password().is_none(),
                refuse(
                    Input::PasswordFile,
                    "password in both DSN and POLIS_JOBS_PASSWORD_FILE"
                )
            );
            let bytes = std::fs::read(path)
                .map_err(|_| refuse(Input::PasswordFile, "unreadable password file"))?;
            let bytes = bytes.strip_suffix(b"\n").unwrap_or(&bytes).to_vec();
            ensure!(
                !bytes.is_empty() && bytes.len() <= 65536 && !bytes.contains(&0),
                refuse(Input::PasswordFile, "invalid password file")
            );
            config.password(bytes);
        }
        match transport {
            TransportKind::Tls { ca_file, .. } => {
                let pem = std::fs::read_to_string(ca_file)
                    .map_err(|_| refuse(Input::CaFile, "unreadable CA file"))?;
                let mut builder = TlsConnector::builder();
                builder
                    .disable_built_in_roots(true)
                    .min_protocol_version(Some(Protocol::Tlsv12));
                let end = "-----END CERTIFICATE-----";
                let mut count = 0;
                for part in pem.split_inclusive(end) {
                    if part.trim().is_empty() {
                        continue;
                    }
                    ensure!(
                        part.trim_start().starts_with("-----BEGIN CERTIFICATE-----")
                            && part.ends_with(end),
                        refuse(Input::CaFile, "CA file is not a PEM certificate bundle")
                    );
                    builder.add_root_certificate(
                        Certificate::from_pem(part.trim().as_bytes())
                            .map_err(|_| refuse(Input::CaFile, "CA certificate does not parse"))?,
                    );
                    count += 1;
                }
                ensure!(
                    count > 0,
                    refuse(Input::CaFile, "CA file holds no certificate")
                );
                let tls = builder
                    .build()
                    .map_err(|_| refuse(Input::CaFile, "TLS connector"))?;
                Ok(Self::Tls(Box::new(config), tls))
            }
            TransportKind::Local | TransportKind::Loopback => Ok(Self::Plain(Box::new(config))),
        }
    }

    /// Opt-in bounds for route pools. Existing job connectors retain their
    /// transport policy; each route pool supplies its own setup deadline.
    pub fn connect_bounded(
        &self,
        deadline: std::time::Instant,
        io_timeout: Duration,
    ) -> Result<Client> {
        let configure = |config: &PgConfig| {
            let mut config = config.clone();
            config.setup_deadline(Some(deadline));
            let idle = config.get_keepalives_idle().min(Duration::from_secs(2));
            let interval = config
                .get_keepalives_interval()
                .unwrap_or(Duration::from_secs(1))
                .min(Duration::from_secs(1));
            let retries = config.get_keepalives_retries().unwrap_or(3).min(3);
            let user_timeout = config
                .get_tcp_user_timeout()
                .copied()
                .filter(|timeout| !timeout.is_zero())
                .unwrap_or(Duration::from_secs(5))
                .min(Duration::from_secs(5));
            config
                .keepalives(true)
                .keepalives_idle(idle)
                .keepalives_interval(interval)
                .keepalives_retries(retries)
                .tcp_user_timeout(user_timeout);
            config
        };
        let mut client = match self {
            Self::Tls(config, tls) => {
                configure(config).connect(MakeTlsConnector::new(tls.clone()))?
            }
            Self::Plain(config) => configure(config).connect(NoTls)?,
        };
        client.set_deadline(Some(deadline));
        client.set_io_timeout(Some(io_timeout));
        Ok(client)
    }

    pub fn connect(&self) -> Result<Client> {
        Ok(match self {
            Self::Tls(config, tls) => config.connect(MakeTlsConnector::new(tls.clone()))?,
            Self::Plain(config) => config.connect(NoTls)?,
        })
    }

    /// `connect`, with server settings for the whole session given as the
    /// startup `options` (`-c name=value` pairs, as libpq takes them).
    pub fn connect_with_options(&self, options: &str) -> Result<Client> {
        let with = |config: &PgConfig| {
            let mut config = config.clone();
            config.options(options);
            config
        };
        Ok(match self {
            Self::Tls(config, tls) => with(config).connect(MakeTlsConnector::new(tls.clone()))?,
            Self::Plain(config) => with(config).connect(NoTls)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_connector_keeps_the_original_refusal() {
        let Err(error) =
            Connector::from_parts("invalid", &TransportKind::Loopback, None, "polis-jobs/1")
        else {
            panic!("QUEUE_DATABASE_URL");
        };
        let expected = "transport refused: unparseable DSN";
        assert!(
            error.to_string() == expected && format!("{error:?}") == expected,
            "QUEUE_DATABASE_URL"
        );
        assert!(
            error.downcast_ref::<String>().is_some(),
            "QUEUE_DATABASE_URL"
        );
    }

    fn tls() -> TransportKind {
        TransportKind::Tls {
            ca_file: "/nonexistent".into(),
            host_allowlist: vec!["db.internal".into()],
        }
    }

    #[test]
    fn loopback_takes_only_literal_loopback_ips() {
        for dsn in [
            "postgresql://u@127.0.0.1:5/d",
            "postgresql://u@[::1]:5/d",
            "host=127.0.0.1 user=u",
        ] {
            assert!(parse(dsn, &TransportKind::Loopback).is_ok(), "{dsn}");
        }
        for dsn in [
            "postgresql://u@localhost:5/d",
            "postgresql://u@10.0.0.5:5/d",
            "postgresql://u@db.internal/d",
            "host=/tmp user=u",
            "host=127.0.0.1 hostaddr=10.0.0.5 user=u",
        ] {
            assert!(parse(dsn, &TransportKind::Loopback).is_err(), "{dsn}");
        }
    }

    #[test]
    fn tls_is_required_for_non_loopback_hosts() {
        assert!(parse("postgresql://u@db.internal/d", &tls()).is_ok());
        assert!(parse("postgresql://u@db.other/d", &tls()).is_err());
        // A Unix socket is refused under tls: local must be chosen explicitly.
        assert!(parse("host=/var/run/postgresql user=u", &tls()).is_err());
        let c = parse("postgresql://u@db.internal/d?sslmode=disable", &tls());
        assert!(matches!(c.map(|c| c.get_ssl_mode()), Ok(SslMode::Require)));
    }

    #[test]
    fn local_takes_only_unix_socket_directories() {
        assert!(parse("host=/var/run/postgresql user=u", &TransportKind::Local).is_ok());
        assert!(parse("postgresql://u@127.0.0.1/d", &TransportKind::Local).is_err());
        assert!(parse("host=relative/dir user=u", &TransportKind::Local).is_err());
    }

    #[test]
    fn tls_accepts_the_importer_derived_dsn_and_rejects_the_libpq_tls_form() {
        // The production queue login reaches the database with libpq verify-full and a
        // pinned CA bundle; the importer hands this parser the same DSN with those two
        // parameters stripped, because the daemon verifies the server itself.
        let kind = TransportKind::Tls {
            ca_file: "/ca/global-bundle.pem".into(),
            host_allowlist: vec!["db.example.internal".into()],
        };
        let derived = "postgresql://import_worker:aZ09aZ09aZ09@db.example.internal:5432/polis";
        let config = parse(derived, &kind);
        // It parses, the host is allowed, and TLS is still demanded (verification is
        // done by the TLS connector, built-in roots off).
        assert!(matches!(
            config.map(|c| c.get_ssl_mode()),
            Ok(SslMode::Require)
        ));
        // The original libpq form is what tokio-postgres cannot read: it is refused.
        let original = "postgresql://import_worker:aZ09aZ09aZ09@db.example.internal:5432/polis\
                        ?sslmode=verify-full&sslrootcert=/ca/global-bundle.pem";
        assert!(parse(original, &kind).is_err());
    }
}
