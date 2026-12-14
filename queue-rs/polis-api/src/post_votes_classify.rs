//! Classification and envelope framing for vote writes. Older services do not
//! know `/_polis/v1/votes/classify` (they decline with 502, so nginx sends the
//! vote to Node) and treat an envelope `POST /api/v3/votes` with
//! `Content-Type: application/vnd.polis.vote-envelope+http` as an unmodelled
//! body on the vote path, answering `502` marked `X-Polis-Vote-Dispatch:
//! not-started` so nginx hands the untouched original vote to Node without any
//! write. Both calls carry the same envelope (request nonce, configuration
//! digest, HTTP message). Source trust comes from the configured writers
//! upstream reached through nginx's loopback relay; the SHA-256 digest binds
//! each reply to those exact envelope bytes, and `X-Polis-Vote-Writer-Gen`
//! pins the write call to the exact build and live process generation that
//! answered `yes`. Classification is purely in-memory with zero database
//! access.
use super::{Caller, Conversations, classify_caller, request_identity, request_reasoned};
use crate::{
    http::{self, Body, Outgoing, Request},
    js::{self, Js},
    params, revocation, route, shutdown,
};
use polis_auth::participant;
use sha2::{Digest, Sha256};
use std::sync::{
    LazyLock,
    atomic::{AtomicU64, Ordering},
};

pub(crate) const CHECK: &str = "/_polis/v1/votes/classify";

/// Content-Type marking a buffered vote write envelope on `POST /api/v3/votes`.
/// Unmodelled by older binaries, which decline it pre-dispatch with a marked
/// `X-Polis-Vote-Dispatch: not-started` 502.
pub(crate) const ENVELOPE_CONTENT_TYPE: &str = "application/vnd.polis.vote-envelope+http";

/// Header binding a terminal 401 revocation refusal to the exact envelope bytes
/// via SHA-256 digest.
pub(crate) const CLASSIFY_HEADER: &str = "X-Polis-Vote-Classify";

/// Header identifying this build and live process generation so a write call
/// hitting any other build or restarted instance declines pre-dispatch to Node.
pub(crate) const GEN_HEADER: &str = "X-Polis-Vote-Writer-Gen";

static GENERATION: LazyLock<String> = LazyLock::new(|| {
    let mut hash = Sha256::new();
    hash.update(env!("POLIS_VERSION").as_bytes());
    hash.update(b":");
    hash.update(env!("GIT_HASH").as_bytes());
    hash.update(b":");
    hash.update(uuid::Uuid::new_v4().as_bytes());
    format!("{:x}", hash.finalize())
});

pub(crate) fn generation() -> &'static str {
    GENERATION.as_str()
}

pub(crate) fn is_envelope(req: &Request) -> bool {
    req.method == "POST"
        && req.path() == super::PATH
        && req.headers.get("content-type") == Some(ENVELOPE_CONTENT_TYPE)
}

/// The proxy hashes one line per switch followed by sorted codes.
pub(crate) fn config_digest(conversations: &Conversations, switches: &[bool]) -> String {
    let Conversations::Listed(codes) = conversations;
    let mut hash = Sha256::new();
    for enabled in switches {
        hash.update(if *enabled { b"1\n" } else { b"0\n" });
    }
    for code in codes {
        hash.update(code.as_bytes());
        hash.update(b"\n");
    }
    format!("{:x}", hash.finalize())
}

/// The expected inner path belongs to the caller, never to the envelope.
pub(crate) fn unpack(outer: &Request, config: &str, path: &str) -> Option<Request> {
    if outer.method != "POST"
        || outer.query().is_some()
        || !outer.body.get(..32)?.iter().all(u8::is_ascii_hexdigit)
        || outer.body.get(32..96)? != config.as_bytes()
    {
        return None;
    }
    let request = http::buffered_request(outer.body.get(96..)?)?;
    (request.method == "POST" && request.path() == path && (1..10000).contains(&request.body.len()))
        .then_some(request)
}

static CLASSIFY_YES: AtomicU64 = AtomicU64::new(0);
static CLASSIFY_FALLBACK: AtomicU64 = AtomicU64::new(0);
static CLASSIFY_REFUSED_401: AtomicU64 = AtomicU64::new(0);
static CLASSIFY_SHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn write_health(body: &mut js::Obj) {
    for (key, counter) in [
        ("classifyYes", &CLASSIFY_YES),
        ("classifyFallback", &CLASSIFY_FALLBACK),
        ("classifyRefused401", &CLASSIFY_REFUSED_401),
        ("classifyShed", &CLASSIFY_SHED),
    ] {
        body.set(key, Js::Num(counter.load(Ordering::Relaxed) as f64));
    }
}

// No dispatcher, writer, signing key, notification pool or database pool of any
// kind: classification cannot touch PostgreSQL or hold a connection permit.
pub(crate) struct Reader<'a> {
    verifier: &'a participant::Verifier,
    admins: &'a [i32],
    identity: bool,
    first_contact: bool,
    conversations: &'a Conversations,
    revocations: revocation::Checker<'a>,
    cors: &'a crate::cors::Cors,
    production: bool,
    local: bool,
    config: String,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(app: &'a route::App) -> Option<Self> {
        let writer = app.post_votes.as_ref()?;
        Some(Self {
            verifier: &writer.verifier,
            admins: &writer.admins,
            identity: writer.identity_no_write,
            first_contact: writer.first_contact.is_some(),
            conversations: &writer.conversations,
            revocations: revocation::Checker::for_writer(
                app.participant_verifier.as_deref(),
                &writer.verifier,
            ),
            cors: &app.cors,
            production: app.production,
            local: app.dev_mode || app.use_network_host,
            config: config_digest(
                &writer.conversations,
                &[
                    writer.identity_no_write,
                    writer.first_contact.is_some(),
                    writer.wait,
                ],
            ),
        })
    }

    pub(crate) fn matches_generation(&self, outer: &Request) -> bool {
        outer.headers.get("x-polis-vote-writer-gen") == Some(generation())
    }

    pub(crate) fn unpack(&self, outer: &Request) -> Option<Request> {
        unpack(outer, &self.config, super::PATH)
    }

    pub(crate) async fn answer(self, outer: Request) -> Outgoing {
        // Pure in-memory work; shed only above a generous concurrent bound.
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
        let Ok(_slot) = SLOTS.try_acquire() else {
            CLASSIFY_SHED.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        let Some(req) = self.unpack(&outer) else {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        if outer.target != CHECK {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        }
        // Terminal before shape, allowlist and shutdown hand-back branches: a
        // withdrawn session must receive 401 for both listed and unlisted
        // conversations and must never fall back to Node.
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        if let Some(auth) = req.headers.get("authorization")
            && self.revocations.refusal(auth, now).is_some()
        {
            CLASSIFY_REFUSED_401.fetch_add(1, Ordering::Relaxed);
            return self.revoked_refusal(&outer.body, &req);
        }
        if shutdown::is_stopping()
            || !self.production
            || !(self.local || req.headers.get("x-forwarded-proto") == Some("https"))
            || !params::body_is_modelled(
                req.headers.get("content-type"),
                req.headers.get("content-encoding"),
            )
            || matches!(
                params::parse_body(req.headers.get("content-type"), true, &req.body),
                params::Body::Invalid
            )
        {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        }
        let Ok((cid, raw, named)) = (if self.identity {
            request_identity(&req)
        } else {
            request_reasoned(&req).map(|(cid, raw)| (cid, raw, None))
        }) else {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        if !self.conversations.answers(&cid) {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        }
        let Ok(fields) = raw.parse_fields() else {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        if !(i32::MIN as f64..=i32::MAX as f64).contains(&fields.tid) {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        }
        let Ok(classified) = classify_caller(
            self.verifier,
            self.admins,
            self.identity,
            self.first_contact,
            req.headers.get("authorization"),
            &cid,
            named,
            now,
        ) else {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        // A tokenless vote without first-contact enabled (or naming an xid) can
        // only produce Node's own refusal or hand back, so send it straight to
        // Node without a second hop.
        if matches!(classified.caller, Caller::Tokenless(_)) || shutdown::is_stopping() {
            CLASSIFY_FALLBACK.fetch_add(1, Ordering::Relaxed);
            return no();
        }
        CLASSIFY_YES.fetch_add(1, Ordering::Relaxed);
        let bytes = format!("yes-v1 {:x}", Sha256::digest(&outer.body)).into_bytes();
        Outgoing {
            status: 200,
            headers: vec![
                ("Content-Length".into(), bytes.len().to_string()),
                (GEN_HEADER.into(), generation().to_owned()),
            ],
            body: Body::Fixed(bytes),
            close: true,
        }
    }

    fn revoked_refusal(&self, outer_body: &[u8], req: &Request) -> Outgoing {
        let mut out = crate::treevite_codes::session_revoked(
            req,
            route::default_head(self.cors.applies(&req.headers)),
        );
        out.headers.push((
            CLASSIFY_HEADER.into(),
            format!("refuse-v1 {:x}", Sha256::digest(outer_body)),
        ));
        out.close = true;
        out
    }
}

fn no() -> Outgoing {
    Outgoing {
        status: 204,
        headers: Vec::new(),
        body: Body::Empty,
        close: true,
    }
}
