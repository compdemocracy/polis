//! `polis-api --check-vote-writer`: with the settings the process would start
//! with, whether the main role's live vote writer would start. It prints one
//! line, `vote writer check: off`, `vote writer check: ok` or `vote writer
//! check: refused: <name>` (a pool, a setting's name, a right, or
//! `deadline`), exits 0, 0 or 3, binds no listener, writes nothing, and ends
//! within one deadline. Each test runs the real binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::TcpListener;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Values the settings carry that no line may ever print.
const LOGIN: &str = "sentinellogin";
const PASSWORD: &str = "sentinel-password-value";
const CODE: &str = "7sentinelcode";

/// The check's own deadline, and the watchdog past which a run is a failure.
const DEADLINE: Duration = Duration::from_secs(20);
const WATCHDOG: Duration = Duration::from_secs(40);

struct Ran {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    took: Duration,
}

/// The real binary with `--check-vote-writer` and exactly `settings`.
fn check(settings: &[(&str, String)]) -> Ran {
    let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
    command
        .arg("--check-vote-writer")
        .env_clear()
        .envs(settings.iter().cloned());
    run(command)
}

fn run(mut command: Command) -> Ran {
    let started = Instant::now();
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > WATCHDOG {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the check did not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let took = started.elapsed();
    let output = child.wait_with_output().unwrap();
    let ran = Ran {
        status: output.status.code(),
        stdout: String::from_utf8(output.stdout)
            .unwrap_or_else(|_| panic!("non-UTF-8 standard output")),
        stderr: String::from_utf8(output.stderr)
            .unwrap_or_else(|_| panic!("non-UTF-8 standard error")),
        took,
    };
    for value in [LOGIN, PASSWORD, CODE, "hidden-check-input"] {
        assert!(
            !ran.stdout.contains(value) && !ran.stderr.contains(value),
            "a setting value reached the output"
        );
    }
    ran
}

/// Exactly one line on standard output, and the exit status.
fn answered(ran: &Ran, line: &str, status: i32) {
    assert!(ran.stderr.is_empty(), "unexpected standard error");
    assert!(
        ran.stdout == format!("{line}\n"),
        "unexpected check verdict for {line}"
    );
    assert_eq!(ran.status, Some(status));
}

/// A participant key pair, as PEM.
fn key_pair() -> (String, String) {
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    (
        String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap(),
        String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap(),
    )
}

/// A loopback port that immediately refuses TCP connections (`ECONNREFUSED`)
/// without racing parallel tests for ephemeral ports.
fn closed_port() -> u16 {
    #[cfg(target_os = "linux")]
    {
        // On Linux, a bound non-listening IPv4 socket reserves its ephemeral
        // port exclusively and sends an immediate TCP RST (ECONNREFUSED) to
        // both the service and the expected-error probe.
        static SOCKET: OnceLock<tokio::net::TcpSocket> = OnceLock::new();
        let socket = SOCKET.get_or_init(|| {
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
            socket
        });
        socket.local_addr().unwrap().port()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // On macOS/BSD, XNU silently drops SYNs sent to a bound non-listening
        // socket instead of sending RST, causing a bare TcpStream::connect to
        // wait for the kernel SYN timeout while polis-api hits its own shorter
        // connect timeout ("timeout waiting for server"). Privileged ports
        // (< 1024) are outside the ephemeral range (49152..65535), so parallel
        // tests binding port 0 cannot steal one and loopback connect refuses
        // immediately with ECONNREFUSED.
        static PORT: OnceLock<u16> = OnceLock::new();
        *PORT.get_or_init(|| {
            for candidate in [1_u16, 9, 7] {
                let addr = std::net::SocketAddr::from(([127, 0, 0, 1], candidate));
                if let Err(err) =
                    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200))
                    && err.kind() == std::io::ErrorKind::ConnectionRefused
                {
                    return candidate;
                }
            }
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            let err = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200))
                .unwrap_err();
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::ConnectionRefused,
                "fallback closed port {port} did not refuse immediately: {err}"
            );
            port
        })
    }
}

fn url(port: u16, database: &str) -> String {
    format!("postgres://{LOGIN}:{PASSWORD}@127.0.0.1:{port}/{database}")
}

/// What the live writer needs, on `writer_url`, with its switches off.
fn writer(writer_url: &str, public: &str) -> Vec<(&'static str, String)> {
    let unreachable = url(closed_port(), "main");
    vec![
        ("TZ", "UTC".into()),
        ("NODE_ENV", "production".into()),
        ("MATH_ENV", "test".into()),
        ("POLIS_API_DB_TRANSPORT", "loopback".into()),
        // The process's other databases answer nothing: the check never
        // touches them (a start would, for the revocation snapshot).
        ("POLIS_API_DATABASE_URL", unreachable.clone()),
        ("DATABASE_URL", unreachable.clone()),
        ("POLIS_API_REVOCATION_DATABASE_URL", unreachable),
        ("POLIS_API_POST_VOTES", "1".into()),
        (
            "POLIS_API_POST_VOTES_CONVERSATIONS",
            format!("2fixture,{CODE}"),
        ),
        ("TOPICAL_COMMENT_RATIO", "0".into()),
        ("SHOULD_USE_TRANSLATION_API", "false".into()),
        ("POLIS_JWT_ISSUER", "fixture".into()),
        ("POLIS_JWT_AUDIENCE", "fixture".into()),
        ("JWT_PUBLIC_KEY", public.into()),
        ("POLIS_API_POST_VOTES_DATABASE_URL", writer_url.into()),
    ]
}

/// `settings` with `name` set to `value`.
fn with(
    mut settings: Vec<(&'static str, String)>,
    name: &'static str,
    value: &str,
) -> Vec<(&'static str, String)> {
    settings.retain(|(k, _)| *k != name);
    settings.push((name, value.into()));
    settings
}

/// The identity and first-contact switches on, with the signing key.
fn every_switch(
    settings: Vec<(&'static str, String)>,
    private: &str,
) -> Vec<(&'static str, String)> {
    let settings = with(settings, "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "1");
    let settings = with(settings, "POLIS_API_POST_VOTES_FIRST_CONTACT", "1");
    with(settings, "JWT_PRIVATE_KEY", private)
}

fn service_failure(settings: &[(&str, String)], name: &str, expected: &str) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
    command.env_clear().envs(settings.iter().cloned());
    let result = run(command);
    assert!(
        result.status == Some(1) && result.stdout.is_empty() && result.stderr == expected,
        "{name}: status={:?} (expected Some(1))\nstdout={:?} (expected empty)\nstderr={:?}\nexpected={:?}",
        result.status,
        result.stdout,
        result.stderr,
        expected,
    );
}

#[test]
fn off_service_keeps_connector_causes() {
    let (_, public) = key_pair();
    let mut settings = with(
        writer(&url(closed_port(), "votes"), &public),
        "POLIS_API_POST_VOTES",
        "0",
    );
    settings = with(settings, "POLIS_API_DB_TRANSPORT", "docker-internal");
    settings = with(settings, "POLIS_API_DB_PLAIN_HOSTS", "127.0.0.1");
    let missing = std::io::Error::from_raw_os_error(2);
    service_failure(
        &with(
            settings.clone(),
            "POLIS_API_DB_PASSWORD_FILE",
            "/missing-api-test/password",
        ),
        "POLIS_API_DB_PASSWORD_FILE",
        &format!("Error: unreadable password file\n\nCaused by:\n    {missing}\n"),
    );
    let invalid = "invalid";
    use anyhow::Context;
    let cause = invalid
        .parse::<postgres::Config>()
        .context("unparseable DSN")
        .err()
        .unwrap();
    service_failure(
        &with(settings, "POLIS_API_DATABASE_URL", invalid),
        "POLIS_API_DATABASE_URL",
        &format!("Error: {cause:?}\n"),
    );
}

#[test]
fn off_service_health_bytes_match_edge() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    // Exact /health JSON bytes returned by released edge (7feb416d7) when both
    // writers are off, no participant keys are configured, and the database is
    // unreachable (HTTP 503). Any added, removed, or reordered field fails here.
    let expected = format!(
        concat!(
            r#"{{"version":"{}","commit":"{}","pools":{{"common":{{"readOnly":true,"reachable":false,"limit":8,"available":8,"acquireTimeoutMs":2000,"statementTimeoutMs":3000,"maxLifetimeMs":300000}}}},"#,
            r#""routing":{{"configuredRoutes":"","enabledSwitches":[]}},"#,
            r#""pcaCache":{{"entries":0,"bytes":0,"maxEntries":300,"maxBytes":201326592,"evictionsEntries":0,"evictionsBytes":0,"oversized":0}},"#,
            r#""identity":{{"tokens_minted_anonymous":0,"tokens_minted_xid":0,"tokens_minted_standard_user":0,"tokens_minted_treevite":0,"participants_created":0,"users_created_anonymous":0,"users_created_oidc":0,"xid_rows_upserted":0,"xid.refused.admin":0,"xid.refused.conversation_owner":0,"xid.refused.owner_flag":0,"xid.refused.site_moderator":0,"xid.refused.oidc_mapped":0,"xid.refused.check_failed":0,"refusal_polis_err_xid_required":0,"refusal_polis_err_xid_not_allowed":0,"refusal_polis_err_treevite_auth_required":0,"refusal_polis_err_domain":0,"refusal_too_many_requests":0,"refusal_invalid_user_data":0,"refusal_authentication_conflict":0,"refusal_user_creation_failed":0,"refusal_authentication_error":0,"refusal_no_authentication_token_found":0,"refusal_invalid_token_format":0,"refusal_invalid_authentication_token":0,"retries_23505":0,"lock_timeouts_55P03":0,"oidc_jwks_misses":0,"oidc_jwks_refresh_failures":0,"oidc_jwks_refresh_successes":0,"signing_failures":0,"handoff_credential_shape":0,"handoff_conversation_scope":0,"handoff_verifier_unavailable":0,"handoff_participant_verification":0,"handoff_participant_membership":0,"handoff_unsupported_kind":0,"handoff_oidc_verification":0,"handoff_oidc_profile":0,"handoff_oidc_mapping":0,"handoff_conversation_missing":0,"handoff_database":0}},"#,
            r#""postVotes":{{"enabled":false,"mode":"off","served":0,"handedBack":0,"durableAcceptedWithDegradedFollowOn":0,"unknown":0,"writerAcquireAlarmHits":0,"inFlight":0,"notificationsInFlight":0,"notificationDropped":0}},"#,
            r#""postComments":{{"enabled":false,"mode":"off","served":0,"handedBack":0,"unknown":0,"inFlight":0,"notificationsInFlight":0,"notificationDropped":0,"handBackReasons":{{}}}},"#,
            r#""postTreeviteWaves":{{"enabled":false}},"#,
            r#""treeviteWrite":{{"enabled":false,"dispatchLimit":8,"cryptoWorkers":4,"dispatchDeadlineMs":1000}},"#,
            r#""treeviteRevocations":{{"loaded":false}},"#,
            r#""treeviteCodeWrites":false,"participantKeysLoaded":false,"participantPublicKeyFingerprint":null,"#,
            r#""conversationPageServed":0,"conversationPageFallback":0,"status":"degraded","#,
            r#""participantServed":0,"participantFallback":0,"connectionServed":0,"connectionFallback":0,"#,
            r#""reportExportServed":0,"reportExportFallback":0,"perfStatsServed":0,"perfStatsFallback":0,"#,
            r#""robotsServed":0,"robotsFallback":0,"opsCatchallServed":0,"opsCatchallFallback":0,"#,
            r#""opsPageServed":0,"opsPageFallback":0,"opsWhoamiServed":0,"opsWhoamiFallback":0,"#,
            r#""delphiReportsServed":0,"delphiReportsFallback":0,"delphiVisualizationsServed":0,"delphiVisualizationsFallback":0,"#,
            r#""topicStatsServed":0,"topicStatsFallback":0,"delphiLogsServed":0,"delphiLogsFallback":0,"#,
            r#""delphiRunServed":0,"delphiRunFallback":0,"delphiResultServed":0,"delphiResultFallback":0,"#,
            r#""delphiTopicMapServed":0,"delphiTopicMapFallback":0,"#,
            r#""delphiTopicMap":{{"inFlight":0,"maxInFlight":0,"busy":0,"sent":0,"notModified":0,"heldBytes":0,"maxHeldBytes":0,"checked":0,"rewrites":0,"maxRewriting":0,"formsReused":0,"formsKept":0,"formBytesKept":0}},"#,
            r#""delphiTopicReportServed":0,"delphiTopicReportFallback":0,"#,
            r#""delphiTopicReport":{{"inFlight":0,"busy":0,"sent":0,"notModified":0,"made":0,"madeOfOlder":0,"leftOut":0,"formsKept":0}},"#,
            r#""delphiBlocs":{{"inFlight":0,"busy":0,"sent":0,"notModified":0,"made":0,"formsKept":0}},"#,
            r#""collectiveStatementServed":0,"collectiveStatementFallback":0,"delphiReadServed":0,"delphiReadFallback":0,"#,
            r#""databaseServed":0,"databaseFallback":0,"contextsServed":0,"contextsFallback":0,"#,
            r#""domainWhitelistServed":0,"domainWhitelistFallback":0,"metadataQuestionsServed":0,"metadataQuestionsFallback":0,"#,
            r#""metadataAnswersServed":0,"metadataAnswersFallback":0,"reportCommentsServed":0,"reportCommentsFallback":0,"#,
            r#""moderationCommentsServed":0,"moderationCommentsFallback":0,"participantCommentsServed":0,"participantCommentsFallback":0,"#,
            r#""participantsReadServed":0,"participantsReadFallback":0,"ptptoisServed":0,"ptptoisFallback":0,"#,
            r#""myInvitesCsvServed":0,"myInvitesCsvFallback":0,"bidServed":0,"bidFallback":0,"#,
            r#""locationsServed":0,"locationsFallback":0,"votesReadServed":0,"votesReadFallback":0,"#,
            r#""votesFamousServed":0,"votesFamousFallback":0,"#,
            r#""votesFamousHandbacks":{{"off":0,"request":0,"identity":0,"conversation":0,"math_unreadable":0,"math_incoherent":0,"math_shape":0,"ambiguous_rows":0,"oversize":0,"database":0,"deadline":0}},"#,
            r#""metadataReadServed":0,"metadataReadFallback":0,"metadataQueryServed":0,"metadataQueryFallback":0,"#,
            r#""metadataChoicesServed":0,"metadataChoicesFallback":0,"recentStartedServed":0,"recentStartedFallback":0,"#,
            r#""recentActivityServed":0,"recentActivityFallback":0,"treeviteWavesServed":0,"treeviteWavesFallback":0,"#,
            r#""treeviteInvitesServed":0,"treeviteInvitesFallback":0,"treeviteCsvServed":0,"treeviteCsvFallback":0,"#,
            r#""conversationPreloadServed":0,"conversationPreloadFallback":0,"participationReadServed":0,"participationReadFallback":0,"#,
            r#""allConversationsServed":0,"allConversationsFallback":0,"reportsReadServed":0,"reportsReadFallback":0,"#,
            r#""bidToPidServed":0,"bidToPidFallback":0,"conversationStatsServed":0,"conversationStatsFallback":0,"#,
            r#""statementImportanceServed":0,"statementImportanceFallback":0,"topicSelectionsServed":0,"topicSelectionsFallback":0,"#,
            r#""treeviteMyInvitesServed":0,"treeviteMyInvitesFallback":0,"topicPrioritizeServed":0,"topicPrioritizeFallback":0,"#,
            r#""legacyConversationsServed":0,"legacyConversationsFallback":0,"treeviteMeServed":0,"treeviteMeFallback":0,"#,
            r#""xidReportServed":0,"xidReportFallback":0,"einvitesReadServed":0,"einvitesReadFallback":0,"#,
            r#""integratePageServed":0,"integratePageFallback":0,"adminPageServed":0,"adminPageFallback":0,"#,
            r#""mathEnv":"python","served":0,"failed":0,"nextCommentServed":0,"nextCommentFallback":0}}"#
        ),
        env!("POLIS_VERSION"),
        env!("GIT_HASH"),
    );

    for off in [None, Some(""), Some("0")] {
        let port = {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let listen = format!("127.0.0.1:{port}");
        struct Reaped(std::process::Child);
        impl Drop for Reaped {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
        command
            .env_clear()
            .env("POLIS_API_DATABASE_URL", url(1, "main"))
            .env("POLIS_API_DB_TRANSPORT", "loopback")
            .env("MATH_ENV", "python")
            .env("POLIS_API_LISTEN", &listen)
            .env("POLIS_API_POST_COMMENTS", "0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(value) = off {
            command.env("POLIS_API_POST_VOTES", value);
        }
        let mut service = Reaped(command.spawn().unwrap());
        let started = Instant::now();
        let mut response = Vec::new();
        while started.elapsed() < Duration::from_secs(10) {
            if let Some(status) = service.0.try_wait().unwrap() {
                panic!("polis-api exited early ({status})");
            }
            if let Ok(mut stream) = TcpStream::connect(&listen) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .write_all(
                        b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                stream.read_to_end(&mut response).unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        drop(service);
        let split = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response header boundary");
        let head = std::str::from_utf8(&response[..split]).unwrap();
        let body = &response[split + 4..];
        assert!(head.starts_with("HTTP/1.1 503 "), "off={off:?} head={head}");
        assert_eq!(
            std::str::from_utf8(body).unwrap(),
            expected,
            "off={off:?} /health bytes drifted from released edge"
        );
    }
}

#[test]
fn off_service_keeps_bad_setting_missing_key_and_unreachable_database_output() {
    let (_, public) = key_pair();
    let settings = with(
        writer(&url(closed_port(), "votes"), &public),
        "POLIS_API_POST_VOTES",
        "0",
    );
    service_failure(
        &with(settings.clone(), "POLIS_API_DB_POOL", "0"),
        "POLIS_API_DB_POOL",
        "Error: POLIS_API_DB_POOL must be 1..=64\n",
    );
    let mut missing = with(
        settings.clone(),
        "JWT_PUBLIC_KEY_PATH",
        "/missing-api-test/public",
    );
    missing.retain(|(name, _)| *name != "JWT_PUBLIC_KEY");
    service_failure(
        &missing,
        "JWT_PUBLIC_KEY_PATH",
        "Error: JWT_PUBLIC_KEY_PATH could not be read; set JWT_PUBLIC_KEY or JWT_PUBLIC_KEY_PATH to a readable key file\n",
    );
    let refused = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], closed_port())),
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(
        refused.kind(),
        std::io::ErrorKind::ConnectionRefused,
        "closed_port() must refuse immediately, got {refused}"
    );
    service_failure(
        &with(settings, "POLIS_API_PARTICIPANT_READS", "1"),
        "POLIS_API_REVOCATION_DATABASE_URL",
        &format!("Error: database unavailable: error connecting to server: {refused}\n"),
    );
}

#[test]
fn shadow_observer_keeps_dsn_and_verifier_failure_output() {
    let (_, public) = key_pair();
    let mut settings = with(
        writer(&url(closed_port(), "votes"), &public),
        "POLIS_API_POST_VOTES",
        "observe",
    );
    for (name, value) in [
        ("POLIS_API_ROLE", "shadow"),
        ("POLIS_API_SHADOW_LISTEN", "127.0.0.1:0"),
        ("POLIS_API_SHADOW_MAX_PER_SECOND", "1"),
    ] {
        settings = with(settings, name, value);
    }
    let mut missing = settings.clone();
    missing.retain(|(name, _)| *name != "POLIS_API_POST_VOTES_DATABASE_URL");
    service_failure(
        &missing,
        "POLIS_API_POST_VOTES_DATABASE_URL",
        "Error: post votes requires an explicit primary database\n\nCaused by:\n    environment variable not found\n",
    );
    service_failure(
        &with(settings.clone(), "POLIS_JWT_ISSUER", ""),
        "POLIS_JWT_ISSUER",
        "Error: invalid participant verifier configuration\n",
    );
    missing = settings;
    missing.retain(|(name, _)| *name != "JWT_PUBLIC_KEY");
    service_failure(
        &missing,
        "JWT_PUBLIC_KEY",
        "Error: post votes requires the participant public key: POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE, or the participant keys the process loads (JWT_PUBLIC_KEY or JWT_PUBLIC_KEY_PATH)\n",
    );
}

#[test]
fn off_when_the_main_role_builds_no_writer() {
    let (_, public) = key_pair();
    let settings = writer(&url(closed_port(), "votes"), &public);
    // A listener on the address a start would bind: the check never binds.
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    held.set_nonblocking(true).unwrap();
    let listen = held.local_addr().unwrap().to_string();
    for off in [
        settings
            .iter()
            .filter(|(k, _)| *k != "POLIS_API_POST_VOTES")
            .cloned()
            .collect(),
        with(settings.clone(), "POLIS_API_POST_VOTES", "0"),
        with(settings.clone(), "POLIS_API_POST_VOTES", ""),
        // The shadow role never builds the live writer.
        with(
            with(settings.clone(), "POLIS_API_ROLE", "shadow"),
            "POLIS_API_POST_VOTES",
            "observe",
        ),
    ] {
        let ran = check(&with(off, "POLIS_API_LISTEN", &listen));
        answered(&ran, "vote writer check: off", 0);
    }
    assert!(
        held.accept().is_err(),
        "the check connected to the listen address"
    );
}

#[cfg(unix)]
#[test]
fn invalid_worker_counts_have_one_fixed_verdict() {
    use std::os::unix::ffi::OsStrExt;
    for value in [
        b"hidden-check-input".as_slice(),
        b"0",
        b"hidden-check-input\xff",
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
        command
            .arg("--check-vote-writer")
            .env_clear()
            .env("TOKIO_WORKER_THREADS", std::ffi::OsStr::from_bytes(value));
        answered(
            &run(command),
            "vote writer check: refused: TOKIO_WORKER_THREADS",
            3,
        );
    }
}

#[cfg(unix)]
#[test]
fn a_stalled_key_mount_is_bounded_in_both_processes() {
    let fifo = std::env::temp_dir().join(format!("writer-keys-{}", std::process::id()));
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let results = std::thread::scope(|scope| {
        let launch = |check_only| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
            if check_only {
                command.arg("--check-vote-writer");
            }
            command
                .env_clear()
                .env("POLIS_API_POST_VOTES", "1")
                .env("JWT_PUBLIC_KEY_PATH", &fifo);
            run(command)
        };
        let service = scope.spawn(move || launch(false));
        let check = scope.spawn(move || launch(true));
        (service.join(), check.join())
    });
    std::fs::remove_file(fifo).unwrap();
    let (service, check) = (results.0.unwrap(), results.1.unwrap());
    answered(&check, "vote writer check: refused: deadline", 3);
    assert!(service.status != Some(0) && service.stderr.contains("deadline"));
    for took in [service.took, check.took] {
        assert!(
            took >= DEADLINE - Duration::from_millis(200)
                && took < DEADLINE + Duration::from_secs(2)
        );
    }
}

#[test]
fn configuration_failures_name_the_input_and_never_print_its_value() {
    let (_, public) = key_pair();
    let settings = writer(&url(closed_port(), "votes"), &public);
    for name in [
        "POLIS_API_POST_VOTES_DATABASE_URL",
        "POLIS_API_POST_VOTES",
        "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE",
        "POLIS_API_POST_VOTES_FIRST_CONTACT",
        "POLIS_API_POST_VOTES_WAIT",
        "POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE",
        "POLIS_API_DB_TRANSPORT",
        "POLIS_API_DB_PASSWORD_FILE",
        "POLIS_API_WRITER_PRIORITIES_CACHE_BYTES",
        "TOPICAL_COMMENT_RATIO",
        "SHOULD_USE_TRANSLATION_API",
        "ADMIN_UIDS",
        "JWT_PRIVATE_KEY",
        "JWT_PUBLIC_KEY",
        "JWT_PRIVATE_KEY_PATH",
        "POLIS_API_ROLE",
        "TOKIO_WORKER_THREADS",
    ] {
        let ran = check(&with(settings.clone(), name, "hidden-check-input"));
        answered(&ran, &format!("vote writer check: refused: {name}"), 3);
    }
    for name in ["POLIS_JWT_ISSUER", "POLIS_JWT_AUDIENCE"] {
        let ran = check(&with(settings.clone(), name, ""));
        answered(&ran, &format!("vote writer check: refused: {name}"), 3);
    }
    let sensitive = "hidden-check-input";
    let missing_file = |name| {
        with(
            settings
                .iter()
                .filter(|(k, _)| *k != "JWT_PUBLIC_KEY")
                .cloned()
                .collect(),
            name,
            sensitive,
        )
    };
    answered(
        &check(&missing_file("JWT_PUBLIC_KEY_PATH")),
        "vote writer check: refused: JWT_PUBLIC_KEY_PATH",
        3,
    );
    for (name, value, transport) in [
        ("POLIS_API_DB_CA_FILE", sensitive, "tls"),
        ("POLIS_API_DB_HOST_ALLOWLIST", sensitive, "tls"),
        ("POLIS_API_DB_PLAIN_HOSTS", sensitive, "docker-internal"),
    ] {
        let mut case = with(settings.clone(), "POLIS_API_DB_TRANSPORT", transport);
        case = with(case, "POLIS_API_DB_HOST_ALLOWLIST", "127.0.0.1");
        case = with(case, "POLIS_API_DB_CA_FILE", "unused-test-ca");
        case = with(
            case,
            "POLIS_API_POST_VOTES_DATABASE_URL",
            "postgres://127.0.0.1/votes",
        );
        answered(
            &check(&with(case, name, value)),
            &format!("vote writer check: refused: {name}"),
            3,
        );
    }
    for name in [
        "POLIS_JWT_ISSUER",
        "POLIS_JWT_AUDIENCE",
        "POLIS_API_PARTICIPANT_READS",
    ] {
        answered(
            &check(&with(settings.clone(), name, sensitive)),
            "vote writer check: refused: vote append pool",
            3,
        );
    }
    answered(
        &check(&with(
            settings,
            "POLIS_API_POST_VOTES_CONVERSATIONS",
            "hidden-check-input",
        )),
        "vote writer check: refused: POLIS_API_POST_VOTES_CONVERSATIONS",
        3,
    );
}

#[test]
fn refused_for_a_malformed_list_naming_the_setting() {
    let (_, public) = key_pair();
    let settings = writer(&url(closed_port(), "votes"), &public);
    for list in [
        format!("{CODE},{CODE}"),
        format!("{CODE}-x"),
        "all-conversations".into(),
    ] {
        let ran = check(&with(
            settings.clone(),
            "POLIS_API_POST_VOTES_CONVERSATIONS",
            &list,
        ));
        answered(
            &ran,
            "vote writer check: refused: POLIS_API_POST_VOTES_CONVERSATIONS",
            3,
        );
    }
    let ran = check(&with(settings, "POLIS_API_POST_VOTES", "yes"));
    answered(&ran, "vote writer check: refused: POLIS_API_POST_VOTES", 3);
}

#[test]
fn refused_without_the_signing_key_the_first_contact_needs() {
    let (private, public) = key_pair();
    let settings = every_switch(writer(&url(closed_port(), "votes"), &public), &private);
    let ran = check(
        &settings
            .into_iter()
            .filter(|(k, _)| *k != "JWT_PRIVATE_KEY")
            .collect::<Vec<_>>(),
    );
    answered(&ran, "vote writer check: refused: JWT_PRIVATE_KEY", 3);
}

#[test]
fn refused_when_the_database_does_not_answer_naming_the_pool() {
    let (_, public) = key_pair();
    let ran = check(&writer(&url(closed_port(), "votes"), &public));
    answered(&ran, "vote writer check: refused: vote append pool", 3);
}

#[test]
fn refused_at_its_one_deadline_when_the_database_goes_silent() {
    // A database that takes every connection and never answers: six pools,
    // each allowed five seconds to connect, end at the one deadline.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let holder = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            silent.set_nonblocking(true).unwrap();
            let mut held = vec![];
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok((stream, _)) = silent.accept() {
                    held.push(stream);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            held.len()
        })
    };
    let (private, public) = key_pair();
    let ran = check(&every_switch(
        writer(&url(port, "votes"), &public),
        &private,
    ));
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    answered(&ran, "vote writer check: refused: deadline", 3);
    assert!(
        ran.took >= DEADLINE - Duration::from_millis(500)
            && ran.took < DEADLINE + Duration::from_secs(5),
        "the check took {:?}",
        ran.took
    );
    assert!(
        holder.join().unwrap() > 0,
        "the check never tried to connect"
    );
}

#[cfg(feature = "db-tests")]
mod database {
    use super::*;

    /// A database of its own, from the migrations the vote writer's tests
    /// use, and a login holding every right the writer's statements need.
    struct Database {
        admin: postgres::Client,
        name: String,
        url: url::Url,
        login: String,
    }

    impl Database {
        fn new(label: &str) -> Self {
            Self::with_priority_column(label, true)
        }

        fn with_priority_column(label: &str, priority: bool) -> Self {
            let base = std::env::var("POLIS_API_TEST_DATABASE_URL")
                .expect("db-tests requires POLIS_API_TEST_DATABASE_URL");
            let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
            let name = format!("check_writer_{label}_{}", std::process::id());
            let login = format!("{LOGIN}_{label}_{}", std::process::id());
            admin
                .batch_execute(&format!("CREATE DATABASE {name}"))
                .unwrap();
            let mut url = url::Url::parse(&base).expect("POLIS_API_TEST_DATABASE_URL is a URL");
            url.set_path(&format!("/{name}"));
            let db = Self {
                admin,
                name,
                url,
                login,
            };
            let mut c = db.connect();
            for migration in [
                include_str!("../../../server/postgres/migrations/000000_initial.sql"),
                include_str!(
                    "../../../server/postgres/migrations/000003_add_origin_permanent_cookie_columns.sql"
                ),
                include_str!("../../../server/postgres/migrations/000006_update_votes_rule.sql"),
                if priority {
                    include_str!(
                        "../../../server/postgres/migrations/000008_add_comment_priority.sql"
                    )
                } else {
                    ""
                },
                include_str!(
                    "../../../server/postgres/migrations/000010_create_oidc_user_mappings.sql"
                ),
                include_str!("../../../server/postgres/migrations/000016_add_orig_id.sql"),
                include_str!(
                    "../../../server/postgres/migrations/000044_pid_auto_transaction_lock.sql"
                ),
            ] {
                c.batch_execute(migration).unwrap();
            }
            c.batch_execute(&format!(
                "ALTER TABLE conversations ADD treevite_enabled boolean DEFAULT false;
                 ALTER TABLE conversations ADD xid_required boolean DEFAULT false;
                 CREATE ROLE {0} LOGIN PASSWORD '{PASSWORD}';
                 GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO {0};
                 GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {0};",
                db.login
            ))
            .unwrap();
            db
        }

        fn connect(&self) -> postgres::Client {
            postgres::Client::connect(self.url.as_str(), postgres::NoTls).unwrap()
        }

        /// The writer's login on this database.
        fn writer_url(&self) -> String {
            let mut url = self.url.clone();
            url.set_username(&self.login).unwrap();
            url.set_password(Some(PASSWORD)).unwrap();
            url.to_string()
        }

        /// Every row count a vote or a first contact could change, and where
        /// the user number sequence stands.
        fn written(&self) -> Vec<i64> {
            let mut c = self.connect();
            let mut counts: Vec<i64> = [
                "votes",
                "votes_latest_unique",
                "stars",
                "users",
                "participants",
                "participants_extended",
                "event_ptpt_no_more_comments",
                "xids",
            ]
            .iter()
            .map(|table| {
                c.query_one(&format!("select count(*) from {table}"), &[])
                    .unwrap()
                    .get(0)
            })
            .collect();
            let row = c
                .query_one(
                    "select last_value, is_called::int::int8 from users_uid_seq",
                    &[],
                )
                .unwrap();
            counts.extend([row.get::<_, i64>(0), row.get::<_, i64>(1)]);
            counts
        }
    }

    impl Drop for Database {
        fn drop(&mut self) {
            let _ = self
                .admin
                .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name));
            let _ = self
                .admin
                .batch_execute(&format!("DROP ROLE IF EXISTS {}", self.login));
        }
    }

    #[test]
    fn ok_with_every_right_writing_nothing_and_binding_nothing() {
        let db = Database::new("ok");
        let before = db.written();
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        held.set_nonblocking(true).unwrap();
        let listen = held.local_addr().unwrap().to_string();
        let (private, public) = key_pair();
        let plain = writer(&db.writer_url(), &public);
        for settings in [plain.clone(), every_switch(plain, &private)] {
            let ran = check(&with(settings, "POLIS_API_LISTEN", &listen));
            answered(&ran, "vote writer check: ok", 0);
            assert!(!ran.stdout.contains(&db.login) && !ran.stderr.contains(&db.login));
        }
        assert!(
            held.accept().is_err(),
            "the check connected to the listen address"
        );
        assert_eq!(db.written(), before, "the check wrote something");
    }

    // A successful live check must reach the listener. Read only its startup
    // event, then stop and reap this child before returning to the fixture.
    fn starts(settings: &[(&str, String)]) {
        use std::io::BufRead;
        let mut child = Command::new(env!("CARGO_BIN_EXE_polis-api"))
            .env_clear()
            .envs(settings.iter().cloned())
            .env("POLIS_API_LISTEN", "127.0.0.1:0")
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                if serde_json::from_str::<serde_json::Value>(&line)
                    .is_ok_and(|value| value["event"] == "polis_api_listening")
                {
                    let _ = send.send(());
                    break;
                }
            }
        });
        let ready = recv.recv_timeout(WATCHDOG);
        let _ = child.kill();
        child.wait().unwrap();
        reader.join().unwrap();
        assert!(ready.is_ok(), "the live service did not reach its listener");
    }

    #[test]
    fn missing_invoker_rights_refuse_the_command_and_live_startup() {
        let db = Database::new("invoker");
        db.connect()
            .batch_execute(
                "CREATE TABLE treevite_login_codes(zid integer, pid integer, revoked boolean)",
            )
            .unwrap();
        let before = db.written();
        let (private, public) = key_pair();
        let settings = every_switch(writer(&db.writer_url(), &public), &private);
        let service = with(
            with(settings.clone(), "POLIS_API_DATABASE_URL", db.url.as_str()),
            "POLIS_API_REVOCATION_DATABASE_URL",
            db.url.as_str(),
        );
        for (function, expected) in [
            ("pg_catalog.now()", "EXECUTE on now_as_millis()"),
            (
                "pg_catalog.pg_advisory_xact_lock(integer,integer)",
                "EXECUTE on pg_catalog.pg_advisory_xact_lock(integer,integer)",
            ),
            (
                "pg_catalog.set_config(text,text,boolean)",
                "EXECUTE on pg_catalog.set_config(text,text,boolean)",
            ),
            (
                "pg_catalog.json_typeof(json)",
                "EXECUTE on pg_catalog.json_typeof(json)",
            ),
            (
                "pg_catalog.octet_length(text)",
                "EXECUTE on pg_catalog.octet_length(text)",
            ),
            (
                "pg_catalog.generate_series(integer,integer)",
                "EXECUTE on pg_catalog.generate_series(integer,integer)",
            ),
        ] {
            db.connect()
                .batch_execute(&format!(
                    "REVOKE EXECUTE ON FUNCTION {function} FROM PUBLIC"
                ))
                .unwrap();
            if function == "pg_catalog.now()" {
                let mut login =
                    postgres::Client::connect(&db.writer_url(), postgres::NoTls).unwrap();
                let mut tx = login.build_transaction().read_only(true).start().unwrap();
                let error = tx.query_one("select now_as_millis()", &[]).unwrap_err();
                assert_eq!(
                    error.code(),
                    Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
                );
                tx.rollback().unwrap();
            }
            answered(
                &check(&settings),
                &format!("vote writer check: refused: {expected}"),
                3,
            );
            let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
            command.env_clear().envs(service.iter().cloned());
            let live = run(command);
            assert!(live.status != Some(0) && live.stderr.contains(expected));
            db.connect()
                .batch_execute(&format!("GRANT EXECUTE ON FUNCTION {function} TO PUBLIC"))
                .unwrap();
            answered(&check(&settings), "vote writer check: ok", 0);
            starts(&service);
            assert_eq!(db.written(), before);
        }
    }

    #[test]
    fn deadline_after_a_successful_checkout_still_closes_the_process() {
        let db = Database::new("later");
        let before = db.written();
        let (private, public) = key_pair();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut url = url::Url::parse(&db.writer_url()).unwrap();
        let upstream = (
            url.host_str().unwrap().to_string(),
            url.port_or_known_default().unwrap_or(5432),
        );
        url.set_host(Some("127.0.0.1")).unwrap();
        url.set_port(Some(listener.local_addr().unwrap().port()))
            .unwrap();
        let proxy = listener.try_clone().unwrap();
        let (release, close) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let (mut incoming, _) = proxy.accept().unwrap();
            let mut database = std::net::TcpStream::connect(upstream).unwrap();
            let mut reply = database.try_clone().unwrap();
            let mut client = incoming.try_clone().unwrap();
            let send = std::thread::spawn(move || {
                let amount = std::io::copy(&mut incoming, &mut database);
                let _ = database.shutdown(std::net::Shutdown::Write);
                amount
            });
            let _ = std::io::copy(&mut reply, &mut client);
            // Withhold EOF after the database has processed the first client's
            // Terminate. Closing this idle client can now outlive the plan.
            let _ = close.recv_timeout(WATCHDOG);
            drop(client);
            send.join().unwrap().unwrap_or_default()
        });
        let settings = every_switch(writer(url.as_str(), &public), &private);
        let mut monitor = db.connect();
        let (ran, first_completed) = std::thread::scope(|scope| {
            let check = scope.spawn(|| check(&settings));
            let mut completed = false;
            while !completed && !check.is_finished() {
                // Observe the timestamp probe's transaction end on the first
                // connection. A TCP connection alone doesn't prove a checkout.
                completed = monitor.query_one(
                    "SELECT EXISTS (SELECT FROM pg_stat_activity
                     WHERE datname = current_database() AND application_name = 'polis-api-post-votes/1'
                       AND state = 'idle' AND upper(query) IN ('ROLLBACK', 'COMMIT'))", &[]
                ).unwrap().get(0);
                std::thread::sleep(Duration::from_millis(25));
            }
            (check.join().unwrap(), completed)
        });
        let _ = release.send(());
        answered(&ran, "vote writer check: refused: deadline", 3);
        listener.set_nonblocking(true).unwrap();
        assert!(
            first_completed,
            "the first checkout did not finish its read-only probe"
        );
        assert!(listener.accept().is_ok(), "no later checkout");
        assert!(worker.join().unwrap() > 0, "no traffic on first checkout");
        assert!(ran.took < DEADLINE + Duration::from_secs(2));
        assert_eq!(db.written(), before);
    }

    #[test]
    fn table_insert_requires_the_named_vote_history_column() {
        let db = Database::with_priority_column("history", false);
        let (_, public) = key_pair();
        let settings = with(
            with(
                writer(&db.writer_url(), &public),
                "POLIS_API_DATABASE_URL",
                db.url.as_str(),
            ),
            "POLIS_API_REVOCATION_DATABASE_URL",
            db.url.as_str(),
        );
        let before = db.written();
        answered(
            &check(&settings),
            "vote writer check: refused: INSERT on votes",
            3,
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_polis-api"));
        command.env_clear().envs(settings.iter().cloned());
        let live = run(command);
        assert!(
            live.status == Some(1) && live.stderr.contains("INSERT on votes"),
            "INSERT on votes"
        );
        let mut admin = db.connect();
        admin
            .batch_execute(include_str!(
                "../../../server/postgres/migrations/000008_add_comment_priority.sql"
            ))
            .unwrap();
        admin
            .batch_execute(
                "CREATE TABLE treevite_login_codes(zid integer, pid integer, revoked boolean)",
            )
            .unwrap();
        answered(&check(&settings), "vote writer check: ok", 0);
        starts(&settings);
        admin.batch_execute(&format!("REVOKE INSERT ON votes FROM {0}; GRANT INSERT(pid,zid,tid,vote,weight_x_32767,high_priority) ON votes TO {0}", db.login)).unwrap();
        answered(&check(&settings), "vote writer check: ok", 0);
        starts(&settings);
        assert_eq!(db.written(), before);
    }

    #[test]
    fn column_grants_and_sequence_update_can_supply_the_rights() {
        let db = Database::new("columns");
        let before = db.written();
        let (private, public) = key_pair();
        let settings = every_switch(writer(&db.writer_url(), &public), &private);
        db.connect()
            .batch_execute(&format!(
                "
            REVOKE SELECT ON oidc_user_mappings FROM {0};
            GRANT SELECT(uid) ON oidc_user_mappings TO {0};
            REVOKE SELECT ON pg_catalog.pg_settings FROM PUBLIC;
            GRANT SELECT(name,setting) ON pg_catalog.pg_settings TO {0};
            REVOKE UPDATE ON votes_latest_unique FROM {0};
            GRANT UPDATE(vote) ON votes_latest_unique TO {0};
            REVOKE USAGE ON users_uid_seq FROM {0};
            GRANT UPDATE ON users_uid_seq TO {0};",
                db.login
            ))
            .unwrap();
        answered(&check(&settings), "vote writer check: ok", 0);
        db.connect()
            .batch_execute(&format!(
                "REVOKE SELECT(setting) ON pg_catalog.pg_settings FROM {}",
                db.login
            ))
            .unwrap();
        answered(
            &check(&settings),
            "vote writer check: refused: SELECT on pg_catalog.pg_settings.setting",
            3,
        );
        db.connect()
            .batch_execute(&format!(
                "
            GRANT SELECT(setting) ON pg_catalog.pg_settings TO {0};
            REVOKE INSERT ON votes FROM {0};
            GRANT INSERT(pid,zid,tid,vote,weight_x_32767,high_priority) ON votes TO {0};
            REVOKE SELECT ON comment_translations FROM {0};
            GRANT SELECT(zid,tid,src,txt,lang,created) ON comment_translations TO {0};",
                db.login
            ))
            .unwrap();
        answered(
            &check(&settings),
            "vote writer check: refused: SELECT on comment_translations",
            3,
        );
        db.connect()
            .batch_execute(&format!(
                "GRANT SELECT(modified) ON comment_translations TO {}",
                db.login
            ))
            .unwrap();
        answered(&check(&settings), "vote writer check: ok", 0);
        assert_eq!(db.written(), before);
    }

    #[test]
    fn refused_for_a_login_that_cannot_write_a_vote_naming_the_right() {
        let db = Database::new("refused");
        db.connect()
            .batch_execute(&format!("REVOKE INSERT ON votes FROM {}", db.login))
            .unwrap();
        let before = db.written();
        let (_, public) = key_pair();
        let ran = check(&writer(&db.writer_url(), &public));
        answered(&ran, "vote writer check: refused: INSERT on votes", 3);
        assert!(!ran.stdout.contains(&db.login) && !ran.stderr.contains(&db.login));
        assert_eq!(db.written(), before, "the check wrote something");
    }
}

#[test]
fn topical_ratio_accepts_complete_decimals_or_names_the_setting() {
    let (_, public) = key_pair();
    let mut base = writer(&url(closed_port(), "votes"), &public);
    base.retain(|(k, _)| *k != "TOPICAL_COMMENT_RATIO");
    let cases: Vec<(Option<String>, Option<bool>)> =
        serde_json::from_str(include_str!("topical_ratios.json")).unwrap();
    for (ratio, expected) in cases {
        let mut settings = base.clone();
        if let Some(raw) = ratio {
            settings = with(settings, "TOPICAL_COMMENT_RATIO", &raw);
        }
        // Only accepted settings reach the deliberately unreachable pool.
        let reason = if expected.is_some() {
            "vote append pool"
        } else {
            "TOPICAL_COMMENT_RATIO"
        };
        answered(
            &check(&settings),
            &format!("vote writer check: refused: {reason}"),
            3,
        );
    }
}
