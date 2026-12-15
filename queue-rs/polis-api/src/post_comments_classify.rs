//! The private comment question has no route, pool, signer or dispatcher.
//! Membership, duplicates and moderation still require ordinary admission.
//! Only the configured proxy and writer may use this protocol. The digest
//! detects mismatched replies, it does not authenticate an untrusted peer.
use super::{
    eligible_request,
    post_votes::{Conversations, classify as envelope},
};
use crate::{
    http::{Body, Outgoing, Request},
    js::{self, Js},
    params, revocation, route, shutdown,
};
use polis_auth::participant;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const CHECK: &str = "/_polis/v1/comments/classify";
pub(crate) const TYPE: &str = "application/vnd.polis.comment-envelope+http";
pub(crate) const GENERATION: &str = "X-Polis-Comment-Writer-Gen";
pub(crate) const CLASSIFY_HEADER: &str = "X-Polis-Comment-Classify";

static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
static YES: AtomicU64 = AtomicU64::new(0);
static FALLBACK: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static SHED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn slots() -> &'static tokio::sync::Semaphore {
    &SLOTS
}

pub(crate) fn health(body: &mut js::Obj) {
    for (key, count) in [
        ("classifyYes", &YES),
        ("classifyFallback", &FALLBACK),
        ("classifyRefused401", &REFUSED),
        ("classifyShed", &SHED),
    ] {
        body.set(key, Js::Num(count.load(Ordering::Relaxed) as f64));
    }
}

// A generation returned for one envelope cannot admit another, even on
// the same connection or after a replica takes over.
fn binding(outer: &Request) -> String {
    let hash = Sha256::new()
        .chain_update(envelope::generation().as_bytes())
        .chain_update(&outer.body)
        .finalize();
    format!("{hash:x}")
}

pub(crate) struct Reader<'a> {
    verifier: &'a participant::Verifier,
    revocations: revocation::Checker<'a>,
    cors: &'a crate::cors::Cors,
    admins: &'a [i32],
    conversations: &'a Conversations,
    config: &'a str,
    seeds: bool,
    first: bool,
    production: bool,
    local: bool,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(app: &'a route::App) -> Option<Self> {
        let w = app.post_comments.as_ref()?;
        Some(Self {
            verifier: &w.verifier,
            revocations: revocation::Checker::for_writer(app, &w.verifier),
            cors: &app.cors,
            admins: &w.admins,
            conversations: &w.conversations,
            config: &w.config_digest,
            seeds: w.seeds,
            first: w.first_contact.is_some(),
            production: app.production,
            local: app.dev_mode || app.use_network_host,
        })
    }

    pub(crate) fn for_write(&self, outer: &Request) -> Option<Request> {
        if outer.headers.get("content-type") != Some(TYPE) {
            return None;
        }
        if outer.headers.get("x-polis-comment-writer-gen") != Some(binding(outer).as_str()) {
            return None;
        }
        // The normal route verifies the token, checks the current revocation
        // snapshot and resolves the participant from the primary.
        envelope::unpack(outer, self.config, super::PATH)
    }

    pub(crate) async fn answer(self, outer: Request) -> Outgoing {
        self.answer_with_hook(outer, || {}).await
    }

    pub(crate) async fn answer_with_hook(
        self,
        outer: Request,
        before_verify: impl FnOnce(),
    ) -> Outgoing {
        let Ok(_permit) = SLOTS.try_acquire() else {
            SHED.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        let Some(req) =
            envelope::unpack(&outer, self.config, super::PATH).filter(|_| outer.target == CHECK)
        else {
            return fallback();
        };
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        let auth = req.headers.get("authorization");
        // Terminal before shape, allowlist and shutdown hand-back branches: a
        // withdrawn session must receive 401 for both listed and unlisted
        // conversations and must never fall back to Node.
        if let Some(raw) = auth
            && self.revocations.refusal(raw, now).is_some()
        {
            return self.revoked(&outer, &req);
        }
        let Ok((cid, _)) = eligible_request(&req, self.seeds, self.production, self.local) else {
            return fallback();
        };
        let content = req.headers.get("content-type");
        if shutdown::is_stopping()
            || !self.conversations.answers(&cid)
            || !params::body_is_modelled(content, req.headers.get("content-encoding"))
            || matches!(
                params::parse_body(content, true, &req.body),
                params::Body::Invalid
            )
        {
            return fallback();
        }
        before_verify();
        match auth {
            None if self.first => {}
            Some(raw) => {
                let Some(identity) = self.verifier.verify(raw, &cid, now) else {
                    // A revocation refresh can install a withdrawal between
                    // the early refusal check and verify; refuse with 401
                    // instead of handing back to Node.
                    if self.revocations.refusal(raw, now).is_some() {
                        return self.revoked(&outer, &req);
                    }
                    return fallback();
                };
                if self.admins.contains(&identity.uid().0) {
                    return fallback();
                }
            }
            None => return fallback(),
        }
        if shutdown::is_stopping() {
            return fallback();
        }
        YES.fetch_add(1, Ordering::Relaxed);
        let generation = binding(&outer);
        let hash = Sha256::new()
            .chain_update(&outer.body)
            .chain_update(generation.as_bytes())
            .finalize();
        let bytes = format!("yes-v1 {hash:x}").into_bytes();
        Outgoing {
            status: 200,
            headers: vec![
                ("Content-Length".into(), bytes.len().to_string()),
                (GENERATION.into(), generation),
            ],
            body: Body::Fixed(bytes),
            close: true,
        }
    }

    fn revoked(&self, outer: &Request, req: &Request) -> Outgoing {
        REFUSED.fetch_add(1, Ordering::Relaxed);
        let mut out = crate::treevite_codes::session_revoked(
            req,
            route::default_head(self.cors.applies(&req.headers)),
        );
        out.headers.push((
            CLASSIFY_HEADER.into(),
            format!("refuse-v1 {:x}", Sha256::digest(&outer.body)),
        ));
        out.close = true;
        out
    }
}

fn fallback() -> Outgoing {
    FALLBACK.fetch_add(1, Ordering::Relaxed);
    no()
}

fn no() -> Outgoing {
    Outgoing {
        status: 204,
        headers: vec![],
        body: Body::Empty,
        close: true,
    }
}
