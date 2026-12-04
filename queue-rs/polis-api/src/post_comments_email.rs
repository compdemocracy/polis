//! The moderators' email for a comment stored in a conversation with strict
//! moderation, as Node sends it (`server/src/routes/comments.ts`,
//! `sendCommentModerationEmail`, and `server/src/email/senders.ts`,
//! `sendTextEmail`): the same recipients, subject, bodies and sender, through
//! SES's SendEmail (API v2), at `SES_ENDPOINT` when that is set (the local
//! emulator) and otherwise SES in `AWS_REGION`, with Node's credentials:
//! `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` when both are set,
//! otherwise the default chain.
//!
//! Switched off unless `POLIS_API_POST_COMMENTS_MODERATION_EMAIL=1`, which
//! only the live comment handler reads; the shadow role refuses `1`, so a
//! copy never sends an email.
//!
//! Nothing here is on the reply's path. The handler schedules the work after
//! the comment is committed and answers without waiting for it. The work runs
//! on a bounded lane (`MAX_PENDING`; beyond it the email is dropped and
//! counted, never queued), reads on a pool of its own (one read-only
//! connection, shared with no comment, vote or next-comment pool), returns
//! that connection before anything is sent, and bounds every send
//! (`SEND_TIMEOUT`). A failed read or send is logged and counted and the
//! comment stays stored, as in Node, which logs `polis_err_sending_email`
//! and answers the comment all the same. A log line carries the conversation
//! number and a reason, never an address, a name or the text.
//!
//! A failed send is retried as Node's SES client retries it (the AWS SDK's
//! standard mode, `Ses::retry`), every attempt inside that one bound.
//!
//! One difference of order: Node reads the count and the recipients before
//! it answers, and sends after; here both happen after the answer.
use crate::{
    db,
    js::{Js, Obj},
    post_comments_decision::UNMODERATED,
};
use anyhow::{Context, Result};
use aws_credential_types::{
    Credentials,
    provider::{ProvideCredentials, SharedCredentialsProvider},
};
use polis_queue_adapter::jobs::transport::Connector;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

/// The live handler's switch. Unset, empty or `0` is off: a strict
/// conversation's comment is handed back to Node, as before it existed.
pub(crate) const SWITCH: &str = "POLIS_API_POST_COMMENTS_MODERATION_EMAIL";
/// Emails being looked up or sent at once; beyond it one is dropped.
const MAX_PENDING: usize = 16;
/// One send, from connecting to the answer.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Reading credentials from the default chain.
const CREDENTIALS_TIMEOUT: Duration = Duration::from_secs(3);
/// Node's moderation link (`createProdModerationUrl`), not configurable there.
const MODERATION_URL: &str = "https://pol.is/m/";
const SES_SIGNING_NAME: &str = "ses";
const SES_PATH: &str = "/v2/email/outbound-emails";

pub(crate) fn parse_switch(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("{SWITCH} must be unset, 0 or 1"),
    }
}

/// What a role does with the switch: the shadow role never sends, so `1`
/// there is refused rather than ignored.
pub(crate) fn mode(observe: bool, on: bool) -> Result<bool> {
    if observe && on {
        anyhow::bail!("{SWITCH} is the live handler's switch: the shadow role never sends email");
    }
    Ok(on)
}

/// What the handler does after a comment is stored, besides the author's
/// last interaction, which it updates either way. In a strict conversation
/// with the email switched on, Node's `handle_POST_comments` emails the
/// moderators and upserts no notification task; otherwise it upserts the
/// task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Follow {
    pub(crate) notification_task: bool,
    pub(crate) moderator_email: bool,
}

pub(crate) fn after_store(strict_with_email: bool) -> Follow {
    Follow {
        notification_task: !strict_with_email,
        moderator_email: strict_with_email,
    }
}

/// A moderator as the recipients' read gives them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Moderator {
    pub(crate) hname: Option<String>,
    pub(crate) email: Option<String>,
}

impl Moderator {
    /// Node's `sendEmailByUid`: `hname <email>` when the name is not empty,
    /// the address alone otherwise, unencoded. No address, no email (Node's
    /// send fails and is logged).
    pub(crate) fn recipient(&self) -> Option<String> {
        let email = self.email.as_deref()?;
        Some(match self.hname.as_deref() {
            Some(name) if !name.is_empty() => format!("{name} <{email}>"),
            _ => email.to_owned(),
        })
    }
}

/// What the lookup reads for a conversation with unmoderated comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pending {
    /// The conversation's comments with `mod` 0, Node's `n`.
    pub(crate) count: i64,
    /// The first row of the conversation's codes, as Node's `getZinvite`.
    pub(crate) zinvite: Option<String>,
    pub(crate) moderators: Vec<Moderator>,
}

/// Node's reads, in one checkout of the mailer's own pool: the count of
/// unmoderated comments (none: no email), the users on the site of the
/// conversation's page and its owner (the same UNION), and the code.
pub(crate) fn lookup(c: &mut postgres::Client, zid: i32) -> Result<Option<Pending>> {
    let count: i64 = c
        .query_one(
            "select count(*) from comments where zid = ($1) and mod = ($2)",
            &[&zid, &UNMODERATED],
        )?
        .try_get(0)?;
    if count == 0 {
        return Ok(None);
    }
    let owner: Option<i32> = c
        .query_opt("select owner from conversations where zid = $1", &[&zid])?
        .map(|row| row.try_get::<_, Option<i32>>(0))
        .transpose()?
        .flatten();
    let moderators = c
        .query(
            "select hname, email from (SELECT * FROM users WHERE site_id = (SELECT site_id FROM page_ids WHERE zid = $1) UNION SELECT * FROM users WHERE uid = $2) as moderators",
            &[&zid, &owner],
        )?
        .iter()
        .map(|row| {
            Ok(Moderator {
                hname: row.try_get("hname")?,
                email: row.try_get("email")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let zinvite = c
        .query("select * from zinvites where zid = ($1);", &[&zid])?
        .first()
        .map(|row| row.try_get::<_, Option<String>>("zinvite"))
        .transpose()?
        .flatten();
    Ok(Some(Pending {
        count,
        zinvite,
        moderators,
    }))
}

/// One email, as Node's `sendCommentModerationEmail` composes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) to: String,
    pub(crate) subject: String,
    pub(crate) text: String,
}

/// Node's subject and text. A conversation with no code is written as Node
/// writes `undefined`.
pub(crate) fn compose(count: i64, zinvite: Option<&str>, to: String) -> Message {
    let code = zinvite.unwrap_or("undefined");
    let mut text = count.to_string();
    text.push_str(if count == 1 {
        " Statement is waiting for your review here: "
    } else {
        " Statements are waiting for your review here: "
    });
    text.push_str(MODERATION_URL);
    text.push_str(code);
    text.push_str("\n\nThank you for using Polis.");
    Message {
        to,
        subject: format!("Waiting for review (conversation {code})"),
        text,
    }
}

impl Message {
    /// Node's `sendTextEmail` parameters, the request body of SendEmail.
    pub(crate) fn ses_body(&self, from: &str) -> serde_json::Value {
        let text = &self.text;
        serde_json::json!({
            "Destination": { "ToAddresses": [self.to] },
            "Content": {
                "Simple": {
                    "Subject": { "Charset": "UTF-8", "Data": self.subject },
                    "Body": {
                        "Html": {
                            "Charset": "UTF-8",
                            "Data": format!("{text} + <br><i>Polis is powered by donations from people like you. Donate at <a href=\"https://donorbox.org/geo-polis\">https://donorbox.org/geo-polis</a>.</i><br>"),
                        },
                        "Text": {
                            "Charset": "UTF-8",
                            "Data": format!("{text} - Polis is powered by donations from people like you. Donate at https://donorbox.org/geo-polis."),
                        },
                    },
                },
            },
            "FromEmailAddress": from,
        })
    }
}

pub(crate) type Sending<'a> = Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send + 'a>>;

/// Where an email goes. Its error is one word of a closed set.
pub(crate) trait Transport: Send + Sync {
    fn send<'a>(&'a self, from: &'a str, message: &'a Message) -> Sending<'a>;
}

/// SES's SendEmail over HTTPS (or the emulator's HTTP), signed with SigV4.
pub(crate) struct Ses {
    url: String,
    region: String,
    given: Option<Credentials>,
    chain: tokio::sync::OnceCell<SharedCredentialsProvider>,
    client: reqwest::Client,
    /// The SDK's retry quota for this process (`INITIAL_RETRY_TOKENS`).
    quota: std::sync::Mutex<u32>,
}

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Ses {
    pub(crate) fn from_env() -> Result<Self> {
        let region = setting("AWS_REGION").unwrap_or_else(|| "us-east-1".into());
        let base = setting("SES_ENDPOINT")
            .unwrap_or_else(|| format!("https://email.{region}.amazonaws.com"));
        // Node passes the two keys when both are set, and no session token.
        let given = match (
            setting("AWS_ACCESS_KEY_ID"),
            setting("AWS_SECRET_ACCESS_KEY"),
        ) {
            (Some(id), Some(secret)) => {
                Some(Credentials::new(id, secret, None, None, "environment"))
            }
            _ => None,
        };
        Self::new(&base, &region, given, SEND_TIMEOUT)
    }

    pub(crate) fn new(
        base: &str,
        region: &str,
        given: Option<Credentials>,
        timeout: Duration,
    ) -> Result<Self> {
        // No redirect and no retry inside the HTTP library: the only retries
        // are Node's SDK's, in `send` (`Ses::retry`).
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(CONNECT_TIMEOUT.min(timeout))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .context("the moderators' email HTTP client")?;
        Ok(Self {
            url: format!("{}{SES_PATH}", base.trim_end_matches('/')),
            region: region.to_owned(),
            given,
            chain: tokio::sync::OnceCell::new(),
            client,
            quota: std::sync::Mutex::new(INITIAL_RETRY_TOKENS),
        })
    }

    async fn credentials(&self) -> Option<Credentials> {
        if let Some(given) = &self.given {
            return Some(given.clone());
        }
        let provider = match self.chain.get() {
            Some(provider) => provider.clone(),
            None => {
                let load = aws_config::defaults(aws_config::BehaviorVersion::latest())
                    .region(aws_config::Region::new(self.region.clone()))
                    .load();
                let provider = tokio::time::timeout(CREDENTIALS_TIMEOUT, load)
                    .await
                    .ok()?
                    .credentials_provider()?;
                let _ = self.chain.set(provider.clone());
                provider
            }
        };
        tokio::time::timeout(CREDENTIALS_TIMEOUT, provider.provide_credentials())
            .await
            .ok()?
            .ok()
    }
}

/// Node's SES client (`server/src/email/senders.ts`) retries as the AWS
/// SDK's default, standard mode does (`@smithy/util-retry` and
/// `@smithy/service-error-classification`, copied here): at most
/// `MAX_ATTEMPTS` attempts; only a throttling error (status 429, or a
/// throttling error type whatever the status) or a transient one (500, 502,
/// 503, 504, a transient error type, a timeout or a failed connection) is
/// retried; before retry `n` (from 0) it waits a random fraction of 2^n x
/// 100 ms, x 500 ms after throttling, at most 20 s and no less than the
/// answer's `retry-after`; and a quota of 500 tokens for the process pays 5
/// for a retry, 10 after a transient error, and is refilled on success. All
/// attempts are inside the mailer's one bound on a send (`SEND_TIMEOUT`).
const MAX_ATTEMPTS: u32 = 3;
const RETRY_DELAY_BASE: u64 = 100;
const THROTTLING_RETRY_DELAY_BASE: u64 = 500;
const MAXIMUM_RETRY_DELAY: u64 = 20_000;
const INITIAL_RETRY_TOKENS: u32 = 500;
const RETRY_COST: u32 = 5;
const TIMEOUT_RETRY_COST: u32 = 10;
const NO_RETRY_INCREMENT: u32 = 1;
/// The SDK's `THROTTLING_ERROR_CODES`.
const THROTTLING_ERROR_CODES: [&str; 14] = [
    "BandwidthLimitExceeded",
    "EC2ThrottledException",
    "LimitExceededException",
    "PriorRequestNotComplete",
    "ProvisionedThroughputExceededException",
    "RequestLimitExceeded",
    "RequestThrottled",
    "RequestThrottledException",
    "SlowDown",
    "ThrottledException",
    "Throttling",
    "ThrottlingException",
    "TooManyRequestsException",
    "TransactionInProgressException",
];
/// The SDK's `TRANSIENT_ERROR_CODES` and `TRANSIENT_ERROR_STATUS_CODES`.
const TRANSIENT_ERROR_CODES: [&str; 3] =
    ["TimeoutError", "RequestTimeout", "RequestTimeoutException"];
const TRANSIENT_ERROR_STATUS_CODES: [u16; 4] = [500, 502, 503, 504];

/// How the SDK classes a failed attempt (`getRetryErrorType`); only the
/// first two are retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Throttling,
    Transient,
    Final,
}

/// The SDK's `sanitizeErrorCode` of the `x-amzn-errortype` header.
pub(crate) fn error_code(header: &str) -> &str {
    let code = header.split(',').next().unwrap_or(header);
    let code = code.split(':').next().unwrap_or(code);
    match code.split_once('#') {
        Some((_, name)) => name,
        None => code,
    }
}

/// The SDK's `isThrottlingError` and `isTransientError`, in its order.
pub(crate) fn classify(status: u16, code: Option<&str>) -> ErrorKind {
    let code = code.unwrap_or("");
    if status == 429 || THROTTLING_ERROR_CODES.contains(&code) {
        ErrorKind::Throttling
    } else if TRANSIENT_ERROR_CODES.contains(&code)
        || TRANSIENT_ERROR_STATUS_CODES.contains(&status)
    {
        ErrorKind::Transient
    } else {
        ErrorKind::Final
    }
}

/// The SDK's delay before retry `retry` (from 0), given a random fraction in
/// [0, 1) and the answer's `retry-after`.
pub(crate) fn backoff(
    kind: ErrorKind,
    retry: u32,
    fraction: f64,
    retry_after: Option<Duration>,
) -> Duration {
    let base = if kind == ErrorKind::Throttling {
        THROTTLING_RETRY_DELAY_BASE
    } else {
        RETRY_DELAY_BASE
    };
    let computed = (fraction * f64::from(1_u32 << retry.min(16)) * base as f64)
        .min(MAXIMUM_RETRY_DELAY as f64)
        .floor();
    let computed = Duration::from_millis(computed as u64);
    retry_after
        .map_or(computed, |hint| hint.max(computed))
        .min(Duration::from_millis(MAXIMUM_RETRY_DELAY))
}

/// A fraction in [0, 1), as `Math.random()` gives it (no stronger claim).
pub(crate) fn random_fraction() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    (hasher.finish() >> 11) as f64 / (1_u64 << 53) as f64
}

/// One failed attempt: the word the log gets, its class, and the answer's
/// `retry-after` (seconds, as the SDK reads it).
pub(crate) struct Failure {
    word: &'static str,
    kind: ErrorKind,
    retry_after: Option<Duration>,
}

impl Ses {
    async fn attempt(&self, credentials: &Credentials, body: &str) -> Result<(), Failure> {
        let fail = |word, kind| Failure {
            word,
            kind,
            retry_after: None,
        };
        // Each attempt is signed afresh, as the SDK signs each.
        let signed = sigv4_headers(
            credentials,
            &self.region,
            &self.url,
            body,
            SystemTime::now(),
        )
        .ok_or_else(|| fail("cannot_sign", ErrorKind::Final))?;
        let mut request = self
            .client
            .post(&self.url)
            .header("content-type", "application/json");
        for (name, value) in signed {
            request = request.header(name, value);
        }
        // A timeout, a refused or reset connection: the SDK's transient
        // network errors.
        let response = request
            .body(body.to_owned())
            .send()
            .await
            .map_err(|error| {
                let word = if error.is_timeout() {
                    "timeout"
                } else if error.is_connect() {
                    "connect"
                } else {
                    "transport"
                };
                fail(word, ErrorKind::Transient)
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        // The answer's body is not read: it is not needed, and an error's
        // could name the recipient. Its error type is in a header.
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let code = header("x-amzn-errortype");
        let retry_after = header("retry-after")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(Duration::from_secs_f64);
        drop(response);
        Err(Failure {
            word: if status.is_client_error() {
                "refused"
            } else {
                "unavailable"
            },
            kind: classify(status.as_u16(), code.as_deref().map(error_code)),
            retry_after,
        })
    }

    /// The SDK's `refreshRetryTokenForRetry`: the delay before the next
    /// attempt and what it cost the quota, or None when the failure is final.
    fn retry(&self, retries: u32, failure: &Failure) -> Option<(Duration, u32)> {
        if failure.kind == ErrorKind::Final || retries + 1 >= MAX_ATTEMPTS {
            return None;
        }
        let cost = if failure.kind == ErrorKind::Transient {
            TIMEOUT_RETRY_COST
        } else {
            RETRY_COST
        };
        let mut capacity = self.quota.lock().unwrap_or_else(|p| p.into_inner());
        if *capacity < cost {
            return None;
        }
        *capacity -= cost;
        Some((
            backoff(
                failure.kind,
                retries,
                random_fraction(),
                failure.retry_after,
            ),
            cost,
        ))
    }

    /// The SDK's `recordSuccess`, as it is written there: the quota is given
    /// back the last retry's cost (1 when there was none) and is never left
    /// below its initial size.
    fn succeeded(&self, cost: Option<u32>) {
        let mut capacity = self.quota.lock().unwrap_or_else(|p| p.into_inner());
        *capacity = INITIAL_RETRY_TOKENS.max(*capacity + cost.unwrap_or(NO_RETRY_INCREMENT));
    }
}

impl Transport for Ses {
    fn send<'a>(&'a self, from: &'a str, message: &'a Message) -> Sending<'a> {
        Box::pin(async move {
            let body = serde_json::to_string(&message.ses_body(from)).map_err(|_| "encode")?;
            let credentials = self.credentials().await.ok_or("no_credentials")?;
            let mut retries = 0;
            let mut cost = None;
            loop {
                match self.attempt(&credentials, &body).await {
                    Ok(()) => {
                        self.succeeded(cost);
                        return Ok(());
                    }
                    Err(failure) => {
                        let (delay, paid) = self.retry(retries, &failure).ok_or(failure.word)?;
                        retries += 1;
                        cost = Some(paid);
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        })
    }
}

/// The SigV4 headers of one SendEmail: `authorization`, `x-amz-date` and,
/// with a session token, `x-amz-security-token`. The signature covers the
/// method, the path, the host, `content-type` and the body's SHA-256.
pub(crate) fn sigv4_headers(
    credentials: &Credentials,
    region: &str,
    url: &str,
    body: &str,
    now: SystemTime,
) -> Option<Vec<(String, String)>> {
    use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
    let identity: aws_smithy_runtime_api::client::identity::Identity = credentials.clone().into();
    let params = aws_sigv4::sign::v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name(SES_SIGNING_NAME)
        .time(now)
        .settings(SigningSettings::default())
        .build()
        .ok()?
        .into();
    let request = SignableRequest::new(
        "POST",
        url,
        [("content-type", "application/json")].into_iter(),
        SignableBody::Bytes(body.as_bytes()),
    )
    .ok()?;
    let (instructions, _signature) = sign(request, &params).ok()?.into_parts();
    let (headers, _params) = instructions.into_parts();
    Some(
        headers
            .into_iter()
            .map(|h| (h.name().to_string(), h.value().to_string()))
            .collect(),
    )
}

/// Where the lookup reads.
pub(crate) enum Source {
    Database(Arc<db::Pool>),
    /// A fixed answer, for the tests that need no database.
    #[cfg(test)]
    Fixed(Option<Pending>),
}

#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) scheduled: AtomicU64,
    pub(crate) sent: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) dropped: AtomicU64,
    /// Looked up with no unmoderated comment left: no email, as in Node.
    pub(crate) nothing_pending: AtomicU64,
}

/// The lookup's pool: one read-only connection, a second to get it, a second
/// a statement.
fn read_limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: Duration::from_millis(1000),
        statement_timeout: Duration::from_millis(1000),
        max_lifetime: Duration::from_secs(300),
    }
}

pub(crate) struct Mailer {
    source: Source,
    from: String,
    transport: Arc<dyn Transport>,
    /// The bound on one send, past the transport's own.
    timeout: Duration,
    admitted: Arc<tokio::sync::Semaphore>,
    pub(crate) counts: Counts,
}

impl Mailer {
    pub(crate) fn new(
        source: Source,
        from: String,
        transport: Arc<dyn Transport>,
        timeout: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            source,
            from,
            transport,
            timeout,
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_PENDING)),
            counts: Counts::default(),
        })
    }

    /// The live handler's mailer: Node's sender (`POLIS_FROM_ADDRESS`, which
    /// the switch requires), SES, and a read pool of its own.
    pub(crate) fn from_env(connector: impl Fn(&str) -> Result<Connector>) -> Result<Arc<Self>> {
        let from = setting("POLIS_FROM_ADDRESS")
            .filter(|from| !from.trim().is_empty())
            .with_context(|| {
                format!("{SWITCH}=1 requires POLIS_FROM_ADDRESS, the sender Node uses")
            })?;
        let reads = db::Pool::new(connector("polis-api-comment-email-reads/1")?, read_limits());
        Ok(Self::new(
            Source::Database(reads),
            from,
            Arc::new(Ses::from_env()?),
            SEND_TIMEOUT,
        ))
    }

    /// After a strict conversation's comment is stored: the moderators'
    /// email, in a task of its own. Returns at once, without waiting for a
    /// connection or a send. False when the lane is full: the email is
    /// dropped and counted.
    pub(crate) fn schedule(self: &Arc<Self>, zid: i32) -> bool {
        let Ok(permit) = self.admitted.clone().try_acquire_owned() else {
            let dropped = self.counts.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped.is_power_of_two() {
                eprintln!(
                    "{{\"event\":\"post_comments_moderation_email_dropped\",\"zid\":{zid},\"count\":{dropped}}}"
                );
            }
            return false;
        };
        self.counts.scheduled.fetch_add(1, Ordering::Relaxed);
        let mailer = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            mailer.run(zid).await;
        });
        true
    }

    fn failed(&self, zid: i32, reason: &'static str) {
        let count = self.counts.failed.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "{{\"event\":\"post_comments_moderation_email_failed\",\"zid\":{zid},\"reason\":\"{reason}\",\"count\":{count}}}"
        );
    }

    async fn run(&self, zid: i32) {
        let pending = match &self.source {
            // The connection is returned when the reads end, before any send.
            Source::Database(pool) => pool
                .with(move |c| lookup(c, zid))
                .await
                .map_err(|_| "lookup"),
            #[cfg(test)]
            Source::Fixed(pending) => Ok(pending.clone()),
        };
        let pending = match pending {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                self.counts.nothing_pending.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(reason) => return self.failed(zid, reason),
        };
        for moderator in &pending.moderators {
            let Some(to) = moderator.recipient() else {
                self.failed(zid, "no_address");
                continue;
            };
            let message = compose(pending.count, pending.zinvite.as_deref(), to);
            match tokio::time::timeout(self.timeout, self.transport.send(&self.from, &message))
                .await
            {
                Ok(Ok(())) => {
                    self.counts.sent.fetch_add(1, Ordering::Relaxed);
                }
                Ok(Err(reason)) => self.failed(zid, reason),
                Err(_) => self.failed(zid, "timeout"),
            }
        }
    }

    /// What `/health` says of it, with the switch on.
    pub(crate) fn health(&self) -> Js {
        let mut body = Obj::new();
        body.set("enabled", Js::Bool(true));
        body.set(
            "inFlight",
            Js::Num((MAX_PENDING - self.admitted.available_permits()) as f64),
        );
        for (key, value) in [
            ("scheduled", &self.counts.scheduled),
            ("sent", &self.counts.sent),
            ("failed", &self.counts.failed),
            ("dropped", &self.counts.dropped),
            ("nothingPending", &self.counts.nothing_pending),
        ] {
            body.set(key, Js::Num(value.load(Ordering::Relaxed) as f64));
        }
        Js::Obj(body)
    }
}

#[cfg(test)]
#[path = "post_comments_email_tests.rs"]
mod tests;
