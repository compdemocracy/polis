//! Two private paths. Older services recognize neither. Both read the same
//! envelope (request nonce, configuration digest, HTTP message). A positive
//! reply identifies those bytes, never an authorization to skip admission.
use super::{Admission, Conversations, eligible_request, prepare_read_only};
use crate::{
    http::{self, Body, Outgoing, Request},
    params, route, shutdown,
};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub(crate) const CHECK: &str = "/_polis/v1/votes/classify";
pub(crate) const WRITE: &str = "/_polis/v1/votes/write";

// No dispatcher, writer, signing key, notification pool or writable
// connection. Admission reads only from the existing read-only pools.
pub(crate) struct Reader<'a> {
    admission: Admission<'a>,
    production: bool,
    local: bool,
    math_env: &'a str,
    config: String,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(app: &'a route::App) -> Option<Self> {
        let writer = app.post_votes.as_ref()?;
        let Conversations::Listed(codes) = &writer.conversations;
        let mut hash = Sha256::new();
        for enabled in [
            writer.identity_no_write,
            writer.first_contact.is_some(),
            writer.wait,
        ] {
            hash.update(if enabled { b"1\n" } else { b"0\n" });
        }
        for code in codes {
            hash.update(code.as_bytes());
            hash.update(b"\n");
        }
        Some(Self {
            admission: writer.admission(),
            production: app.production,
            local: app.dev_mode || app.use_network_host,
            math_env: &app.math_env,
            config: format!("{:x}", hash.finalize()),
        })
    }

    pub(crate) fn unpack(&self, outer: &Request) -> Option<Request> {
        if outer.method != "POST"
            || outer.query().is_some()
            || !outer.body.get(..32)?.iter().all(u8::is_ascii_hexdigit)
            || outer.body.get(32..96)? != self.config.as_bytes()
        {
            return None;
        }
        let vote = http::buffered_request(outer.body.get(96..)?)?;
        (vote.method == "POST"
            && vote.path() == super::PATH
            && (1..10000).contains(&vote.body.len()))
        .then_some(vote)
    }

    pub(crate) async fn answer(self, outer: Request) -> Outgoing {
        // Shed before queuing. The proxy owns the total timeout. Dropping
        // admission cannot turn a late read into a write.
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let Ok(_slot) = SLOTS.try_acquire() else {
            return no();
        };
        let Some(req) = self.unpack(&outer) else {
            return no();
        };
        if outer.target != CHECK
            || shutdown::is_stopping()
            || !eligible_request(&req, self.admission.identity, self.production, self.local)
            || !params::body_is_modelled(
                req.headers.get("content-type"),
                req.headers.get("content-encoding"),
            )
            || matches!(
                params::parse_body(req.headers.get("content-type"), true, &req.body),
                params::Body::Invalid
            )
        {
            return no();
        }
        let Some(auth) = req.headers.get("authorization") else {
            return no();
        };
        if self
            .admission
            .verifier
            .check_revocation(auth, (crate::clock::now_ms() / 1000.0) as u64)
            .is_err()
        {
            return no();
        }
        let prepared = prepare_read_only(
            self.math_env,
            self.admission,
            &req,
            route::default_head(false),
            |_| no(),
        );
        if !matches!(tokio::time::timeout(Duration::from_millis(8), prepared).await, Ok(Ok(p)) if p.first_contact.is_none())
            || shutdown::is_stopping()
        {
            return no();
        }
        let bytes = format!("yes-v1 {:x}", Sha256::digest(&outer.body)).into_bytes();
        Outgoing {
            status: 200,
            headers: vec![("Content-Length".into(), bytes.len().to_string())],
            body: Body::Fixed(bytes),
            close: true,
        }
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
