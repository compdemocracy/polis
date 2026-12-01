//! The moderators' email: the message is Node's, it is sent once per
//! recipient for each stored comment it is scheduled for, and a slow,
//! failing or full transport never delays the caller.
use super::*;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FROM: &str = "Example <team@example.invalid>";

fn pending(moderators: usize) -> Pending {
    Pending {
        count: 2,
        zinvite: Some("abc".into()),
        moderators: (0..moderators)
            .map(|i| Moderator {
                hname: Some(format!("Moderator {i}")),
                email: Some(format!("moderator{i}@example.invalid")),
            })
            .collect(),
    }
}

/// Records every send; waits `delay` first, then answers `answer`.
struct Recording {
    delay: Duration,
    answer: Result<(), &'static str>,
    sent: Mutex<Vec<Message>>,
}

impl Recording {
    fn new(delay: Duration, answer: Result<(), &'static str>) -> Arc<Self> {
        Arc::new(Self {
            delay,
            answer,
            sent: Mutex::default(),
        })
    }
}

impl Transport for Recording {
    fn send<'a>(&'a self, _from: &'a str, message: &'a Message) -> Sending<'a> {
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            self.sent.lock().unwrap().push(message.clone());
            self.answer
        })
    }
}

#[test]
fn the_message_is_nodes() {
    let one = compose(1, Some("abc"), "a@example.invalid".into());
    assert_eq!(one.subject, "Waiting for review (conversation abc)");
    assert_eq!(
        one.text,
        "1 Statement is waiting for your review here: https://pol.is/m/abc\n\nThank you for using Polis."
    );
    let many = compose(3, Some("abc"), "a@example.invalid".into());
    assert_eq!(
        many.text,
        "3 Statements are waiting for your review here: https://pol.is/m/abc\n\nThank you for using Polis."
    );
    // Node writes a missing code as JavaScript writes undefined.
    let missing = compose(2, None, "a@example.invalid".into());
    assert_eq!(
        missing.subject,
        "Waiting for review (conversation undefined)"
    );
    assert!(
        missing
            .text
            .ends_with("https://pol.is/m/undefined\n\nThank you for using Polis.")
    );
    let named = Moderator {
        hname: Some("Ada Example".into()),
        email: Some("ada@example.invalid".into()),
    };
    assert_eq!(
        named.recipient().as_deref(),
        Some("Ada Example <ada@example.invalid>")
    );
    let unnamed = Moderator {
        hname: Some(String::new()),
        email: Some("ada@example.invalid".into()),
    };
    assert_eq!(unnamed.recipient().as_deref(), Some("ada@example.invalid"));
    assert_eq!(
        Moderator {
            hname: None,
            email: None
        }
        .recipient(),
        None
    );
}

#[test]
fn the_request_body_is_nodes_send_email_parameters() {
    let message = compose(1, Some("abc"), "Ada <ada@example.invalid>".into());
    let text = "1 Statement is waiting for your review here: https://pol.is/m/abc\n\nThank you for using Polis.";
    let expected = serde_json::json!({
        "Destination": { "ToAddresses": ["Ada <ada@example.invalid>"] },
        "Content": { "Simple": {
            "Subject": { "Charset": "UTF-8", "Data": "Waiting for review (conversation abc)" },
            "Body": {
                "Html": { "Charset": "UTF-8", "Data": format!("{text} + <br><i>Polis is powered by donations from people like you. Donate at <a href=\"https://donorbox.org/geo-polis\">https://donorbox.org/geo-polis</a>.</i><br>") },
                "Text": { "Charset": "UTF-8", "Data": format!("{text} - Polis is powered by donations from people like you. Donate at https://donorbox.org/geo-polis.") },
            },
        }},
        "FromEmailAddress": FROM,
    });
    assert_eq!(message.ses_body(FROM), expected);
}

#[test]
fn the_signature_is_for_ses_in_the_region() {
    let credentials = Credentials::new("AKIDEXAMPLE", "secret", None, None, "test");
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_083_200);
    let headers = sigv4_headers(
        &credentials,
        "us-east-1",
        "https://email.us-east-1.amazonaws.com/v2/email/outbound-emails",
        "{}",
        at,
    )
    .unwrap();
    let authorization = headers
        .iter()
        .find(|(name, _)| name == "authorization")
        .map(|(_, value)| value.as_str())
        .unwrap();
    assert!(
        authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
        "{authorization}"
    );
    assert!(
        authorization.contains("/us-east-1/ses/aws4_request"),
        "{authorization}"
    );
    assert!(headers.iter().any(|(name, _)| name == "x-amz-date"));
}

#[test]
fn the_switch_is_the_live_handlers_and_never_the_shadows() {
    assert!(!parse_switch(None).unwrap());
    assert!(!parse_switch(Some("")).unwrap());
    assert!(!parse_switch(Some("0")).unwrap());
    assert!(parse_switch(Some("1")).unwrap());
    assert!(parse_switch(Some("yes")).is_err());
    assert!(mode(false, true).unwrap());
    assert!(!mode(false, false).unwrap());
    assert!(!mode(true, false).unwrap());
    assert!(mode(true, true).is_err());
}

#[test]
fn a_strict_comment_takes_the_email_in_place_of_the_notification_task() {
    assert_eq!(
        after_store(true),
        Follow {
            notification_task: false,
            moderator_email: true
        }
    );
    assert_eq!(
        after_store(false),
        Follow {
            notification_task: true,
            moderator_email: false
        }
    );
}

async fn settle(mailer: &Arc<Mailer>) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while mailer.admitted.available_permits() < MAX_PENDING {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

/// One stored comment, one schedule: each moderator gets one email, and the
/// caller has its answer before the slow transport has sent anything.
#[tokio::test]
async fn each_moderator_gets_one_email_and_the_caller_does_not_wait() {
    let transport = Recording::new(Duration::from_millis(300), Ok(()));
    let mailer = Mailer::new(
        Source::Fixed(Some(pending(2))),
        FROM.into(),
        transport.clone(),
        Duration::from_secs(2),
    );
    let started = std::time::Instant::now();
    assert!(mailer.schedule(7));
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_millis(50),
        "schedule waited {waited:?}"
    );
    assert!(transport.sent.lock().unwrap().is_empty());
    settle(&mailer).await;
    let sent = transport.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].to, "Moderator 0 <moderator0@example.invalid>");
    assert_eq!(sent[1].to, "Moderator 1 <moderator1@example.invalid>");
    assert_eq!(mailer.counts.sent.load(Ordering::Relaxed), 2);
    assert_eq!(mailer.counts.scheduled.load(Ordering::Relaxed), 1);
    assert_eq!(mailer.counts.failed.load(Ordering::Relaxed), 0);
}

/// No unmoderated comment left when it is looked up: no email, as in Node.
#[tokio::test]
async fn nothing_pending_sends_nothing() {
    let transport = Recording::new(Duration::ZERO, Ok(()));
    let mailer = Mailer::new(
        Source::Fixed(None),
        FROM.into(),
        transport.clone(),
        Duration::from_secs(1),
    );
    assert!(mailer.schedule(7));
    settle(&mailer).await;
    assert!(transport.sent.lock().unwrap().is_empty());
    assert_eq!(mailer.counts.nothing_pending.load(Ordering::Relaxed), 1);
}

/// A failing transport and a hanging one are logged and counted; the
/// caller is answered at once either way.
#[tokio::test]
async fn a_failing_or_hanging_transport_is_counted_and_never_waited_for() {
    let failing = Recording::new(Duration::ZERO, Err("refused"));
    let mailer = Mailer::new(
        Source::Fixed(Some(pending(1))),
        FROM.into(),
        failing,
        Duration::from_secs(1),
    );
    assert!(mailer.schedule(7));
    settle(&mailer).await;
    assert_eq!(mailer.counts.failed.load(Ordering::Relaxed), 1);
    assert_eq!(mailer.counts.sent.load(Ordering::Relaxed), 0);

    let hanging = Recording::new(Duration::from_secs(3600), Ok(()));
    let mailer = Mailer::new(
        Source::Fixed(Some(pending(1))),
        FROM.into(),
        hanging,
        Duration::from_millis(100),
    );
    let started = std::time::Instant::now();
    assert!(mailer.schedule(7));
    assert!(started.elapsed() < Duration::from_millis(50));
    settle(&mailer).await;
    assert_eq!(mailer.counts.failed.load(Ordering::Relaxed), 1);
}

/// A full lane drops the email at once rather than queueing it.
#[tokio::test]
async fn a_full_lane_drops_at_once() {
    let hanging = Recording::new(Duration::from_secs(3600), Ok(()));
    let mailer = Mailer::new(
        Source::Fixed(Some(pending(1))),
        FROM.into(),
        hanging,
        Duration::from_secs(3600),
    );
    for _ in 0..MAX_PENDING {
        assert!(mailer.schedule(7));
    }
    let started = std::time::Instant::now();
    assert!(!mailer.schedule(7));
    assert!(started.elapsed() < Duration::from_millis(50));
    assert_eq!(mailer.counts.dropped.load(Ordering::Relaxed), 1);
    assert_eq!(
        mailer.counts.scheduled.load(Ordering::Relaxed),
        MAX_PENDING as u64
    );
}

/// A one-request HTTP server: answers `status` after `delay`, and hands
/// back what it was sent.
async fn server(
    status: &'static str,
    delay: Duration,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if buf.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
        tokio::time::sleep(delay).await;
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
        );
        let _ = socket.write_all(answer.as_bytes()).await;
    });
    (base, rx)
}

/// The SES transport posts Node's parameters to SendEmail's path, signed,
/// once, and reads a 200 as sent.
#[tokio::test]
async fn ses_posts_nodes_parameters_to_send_email() {
    let (base, request) = server("200 OK", Duration::ZERO).await;
    let credentials = Credentials::new("AKIDEXAMPLE", "secret", None, None, "test");
    let ses = Ses::new(
        &base,
        "us-east-1",
        Some(credentials),
        Duration::from_secs(5),
    )
    .unwrap();
    let message = compose(1, Some("abc"), "Ada <ada@example.invalid>".into());
    ses.send(FROM, &message).await.unwrap();
    let request = request.await.unwrap();
    assert!(
        request.starts_with("POST /v2/email/outbound-emails HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: aws4-hmac-sha256 credential=akidexample/")
    );
    let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
    let sent: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(sent, message.ses_body(FROM));
}

/// A refusal is a named failure, and a server that does not answer is cut at
/// the transport's bound.
#[tokio::test]
async fn ses_refusals_and_silence_are_failures() {
    let credentials = Credentials::new("AKIDEXAMPLE", "secret", None, None, "test");
    let message = compose(1, Some("abc"), "ada@example.invalid".into());
    let (base, _request) = server("400 Bad Request", Duration::ZERO).await;
    let ses = Ses::new(
        &base,
        "us-east-1",
        Some(credentials.clone()),
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(ses.send(FROM, &message).await, Err("refused"));
    let (base, _request) = server("200 OK", Duration::from_secs(3600)).await;
    let ses = Ses::new(
        &base,
        "us-east-1",
        Some(credentials),
        Duration::from_millis(200),
    )
    .unwrap();
    let started = std::time::Instant::now();
    assert_eq!(ses.send(FROM, &message).await, Err("timeout"));
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// The SDK's classes: throttling by status 429 or by error type whatever the
/// status; transient by 500, 502, 503, 504 or a transient type; the rest
/// final, never retried.
#[test]
fn failures_are_classed_as_nodes_sdk_classes_them() {
    assert_eq!(classify(429, None), ErrorKind::Throttling);
    assert_eq!(
        classify(400, Some("LimitExceededException")),
        ErrorKind::Throttling
    );
    assert_eq!(
        classify(
            400,
            Some(error_code(
                "TooManyRequestsException:http://internal.example.invalid/"
            ))
        ),
        ErrorKind::Throttling
    );
    assert_eq!(
        classify(400, Some(error_code("aws.example#ThrottlingException"))),
        ErrorKind::Throttling
    );
    for status in [500, 502, 503, 504] {
        assert_eq!(classify(status, None), ErrorKind::Transient);
    }
    assert_eq!(classify(408, Some("RequestTimeout")), ErrorKind::Transient);
    for status in [400, 403, 404, 501, 505] {
        assert_eq!(classify(status, None), ErrorKind::Final);
    }
    assert_eq!(classify(400, Some("MessageRejected")), ErrorKind::Final);
}

/// The SDK's delay: a fraction of 2^n x 100 ms, or x 500 ms after
/// throttling, at most 20 s, never under the answer's retry-after.
#[test]
fn the_delay_before_a_retry_is_nodes_sdks() {
    let ms = Duration::from_millis;
    assert_eq!(backoff(ErrorKind::Transient, 0, 0.5, None), ms(50));
    assert_eq!(backoff(ErrorKind::Transient, 1, 0.5, None), ms(100));
    assert_eq!(backoff(ErrorKind::Throttling, 0, 0.5, None), ms(250));
    assert_eq!(backoff(ErrorKind::Throttling, 1, 0.999, None), ms(999));
    assert_eq!(backoff(ErrorKind::Throttling, 10, 1.0, None), ms(20_000));
    assert_eq!(
        backoff(ErrorKind::Transient, 0, 0.5, Some(Duration::from_secs(2))),
        Duration::from_secs(2)
    );
    assert_eq!(
        backoff(ErrorKind::Transient, 0, 0.5, Some(Duration::from_secs(60))),
        Duration::from_secs(20)
    );
    for _ in 0..1000 {
        assert!((0.0..1.0).contains(&random_fraction()));
    }
}

/// A server that answers each connection in turn with the next of
/// `answers` (a status line, and any headers after it), counting requests.
async fn answering(answers: Vec<&'static str>) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    tokio::spawn(async move {
        for answer in answers {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            counter.fetch_add(1, Ordering::SeqCst);
            let reply = format!(
                "HTTP/1.1 {answer}\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
            );
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (base, seen)
}

/// The SES transport retries what Node's SDK retries, as often, and nothing
/// else: a passing server error or throttling is sent on a later attempt;
/// throttling every time is three attempts; a refusal or a server error the
/// SDK does not retry is one; an empty quota stops retries.
#[tokio::test]
async fn ses_retries_as_nodes_sdk_does() {
    let credentials = Credentials::new("AKIDEXAMPLE", "secret", None, None, "test");
    let message = compose(1, Some("abc"), "ada@example.invalid".into());
    let ses_at = |base: &str| {
        Ses::new(
            base,
            "us-east-1",
            Some(credentials.clone()),
            Duration::from_secs(5),
        )
        .unwrap()
    };
    for (answers, expected, attempts) in [
        (vec!["503 Service Unavailable", "200 OK"], Ok(()), 2),
        (
            vec!["500 Internal Server Error", "502 Bad Gateway", "200 OK"],
            Ok(()),
            3,
        ),
        (
            vec![
                "400 Bad Request\r\nx-amzn-errortype: LimitExceededException",
                "200 OK",
            ],
            Ok(()),
            2,
        ),
        (vec!["429 Too Many Requests"; 4], Err("refused"), 3),
        (vec!["504 Gateway Timeout"; 4], Err("unavailable"), 3),
        (
            vec![
                "400 Bad Request\r\nx-amzn-errortype: MessageRejected",
                "200 OK",
            ],
            Err("refused"),
            1,
        ),
        (vec!["501 Not Implemented", "200 OK"], Err("unavailable"), 1),
    ] {
        let label = format!("{answers:?}");
        let (base, seen) = answering(answers).await;
        assert_eq!(
            ses_at(&base).send(FROM, &message).await,
            expected,
            "{label}"
        );
        assert_eq!(seen.load(Ordering::SeqCst), attempts, "{label}");
    }
    let (base, seen) = answering(vec!["503 Service Unavailable", "200 OK"]).await;
    let ses = ses_at(&base);
    *ses.quota.lock().unwrap() = TIMEOUT_RETRY_COST - 1;
    assert_eq!(ses.send(FROM, &message).await, Err("unavailable"));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    // A success gives the quota back, never below its initial size.
    let (base, _seen) = answering(vec!["200 OK"]).await;
    let ses = ses_at(&base);
    *ses.quota.lock().unwrap() = 3;
    assert_eq!(ses.send(FROM, &message).await, Ok(()));
    assert_eq!(*ses.quota.lock().unwrap(), INITIAL_RETRY_TOKENS);
}

/// Node's reads against PostgreSQL: the count of unmoderated comments, the
/// users on the site of the conversation's page and its owner, and the
/// first code.
#[cfg(feature = "db-tests")]
#[test]
fn lookup_reads_what_node_reads() {
    let url = std::env::var("POLIS_API_TEST_DATABASE_URL").unwrap();
    let mut c = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let schema = format!("comment_email_test_{}", std::process::id());
    c.batch_execute(&format!(
        "CREATE SCHEMA {schema}; SET search_path={schema};
         CREATE TABLE comments(zid integer, tid integer, mod integer);
         CREATE TABLE conversations(zid integer, owner integer);
         CREATE TABLE users(uid integer, hname text, email text, site_id text);
         CREATE TABLE page_ids(zid integer, site_id text);
         CREATE TABLE zinvites(zid integer, zinvite text);
         INSERT INTO conversations VALUES (1, 10), (2, 20);
         INSERT INTO users VALUES
           (10, 'Owner Example', 'owner@example.invalid', 'site-a'),
           (11, null, 'site@example.invalid', 'site-a'),
           (12, 'Elsewhere', 'elsewhere@example.invalid', 'site-b'),
           (20, '', 'second@example.invalid', null);
         INSERT INTO page_ids VALUES (1, 'site-a');
         INSERT INTO zinvites VALUES (1, 'abc'), (2, 'def');
         INSERT INTO comments VALUES (1, 0, 0), (1, 1, 1), (1, 2, 0), (1, 3, -1), (2, 0, 1);"
    ))
    .unwrap();
    let found = lookup(&mut c, 1).unwrap().unwrap();
    assert_eq!(found.count, 2);
    assert_eq!(found.zinvite.as_deref(), Some("abc"));
    let mut to: Vec<_> = found
        .moderators
        .iter()
        .filter_map(Moderator::recipient)
        .collect();
    to.sort();
    assert_eq!(
        to,
        [
            "Owner Example <owner@example.invalid>",
            "site@example.invalid"
        ]
    );
    assert_eq!(lookup(&mut c, 2).unwrap(), None);
    c.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}
