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
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) const CHECK: &str = "/_polis/v1/comments/classify";
const TYPE: &str = "application/vnd.polis.comment-envelope+http";
const GENERATION: &str = "X-Polis-Comment-Writer-Gen";

static YES: AtomicU64 = AtomicU64::new(0);
static FALLBACK: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static SHED: AtomicU64 = AtomicU64::new(0);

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

// One short-lived, single-use entry per yes, keyed by process generation
// and every byte of the envelope (including the request nonce). Lost replies
// cannot grow this queue. No credential, request body or database handle is
// retained. A missing entry declines before dispatch.
#[derive(Default)]
pub(super) struct Pending(Mutex<VecDeque<Entry>>);
type Entry = (String, Instant, Option<Member>);

pub(crate) struct Member {
    identity: participant::Verified,
    conversation: String,
    credential: [u8; 32],
    checked: u64,
    expires: u64,
}

tokio::task_local! {
    pub(crate) static MEMBER: Member;
}

// The route prelude and any later hand-back consult the current snapshot.
// Even a withdrawal that arrived after classification needs no second RSA
// operation. Only this request's already verified credential can use it.
pub(crate) fn revoked(
    snapshot: &polis_auth::revocation::Revocations,
    raw: &str,
    now: u64,
) -> Option<bool> {
    MEMBER
        .try_with(|m| {
            (m.credential == <[u8; 32]>::from(Sha256::digest(raw))).then(|| {
                m.checked <= now
                    && now < m.expires
                    && snapshot.contains(&m.conversation, m.identity.pid().0 as i32)
            })
        })
        .ok()
        .flatten()
}

pub(super) fn member(
    cid: &str,
    now: u64,
    verify: impl FnOnce() -> Option<participant::Verified>,
) -> Option<participant::Verified> {
    MEMBER
        .try_with(|m| {
            (m.conversation == cid && m.checked <= now && now < m.expires)
                .then(|| m.identity.clone())
        })
        .unwrap_or_else(|_| verify())
}

impl Pending {
    fn remember(&self, key: String, member: Option<Member>) -> bool {
        let Ok(mut entries) = self.0.try_lock() else {
            return false;
        };
        while entries
            .front()
            .is_some_and(|(_, at, _)| at.elapsed() >= Duration::from_secs(1))
        {
            entries.pop_front();
        }
        if entries.len() >= 256 || entries.iter().any(|(k, _, _)| k == &key) {
            return false;
        }
        entries.push_back((key, Instant::now(), member));
        true
    }

    fn take(&self, key: &str) -> Option<Option<Member>> {
        let mut entries = self.0.try_lock().ok()?;
        let index = entries.iter().position(|(k, _, _)| k == key)?;
        let (_, at, member) = entries.remove(index)?;
        (at.elapsed() < Duration::from_secs(1)).then_some(member)
    }
}

pub(crate) struct Reader<'a> {
    verifier: &'a participant::Verifier,
    participant: Option<Arc<participant::Verifier>>,
    cors: &'a crate::cors::Cors,
    pending: &'a Pending,
    admins: &'a [i32],
    conversations: Arc<Conversations>,
    config: String,
    seeds: bool,
    first: bool,
    production: bool,
    local: bool,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(app: &'a route::App) -> Option<Self> {
        let w = app.post_comments.as_ref()?;
        let first = w.first_contact.is_some();
        Some(Self {
            verifier: &w.verifier,
            participant: app.participant_verifier.clone(),
            cors: &app.cors,
            pending: &w.pending,
            admins: &w.admins,
            conversations: w.conversations.clone(),
            config: envelope::config_digest(
                &w.conversations,
                &[w.identity, first, w.wait, w.seeds, w.email.is_some()],
            ),
            seeds: w.seeds,
            first,
            production: app.production,
            local: app.dev_mode || app.use_network_host,
        })
    }

    pub(crate) fn for_write(&self, outer: &Request) -> Option<(Request, Option<Member>)> {
        if outer.headers.get("content-type") != Some(TYPE) {
            return None;
        }
        let key = outer.headers.get("x-polis-comment-writer-gen")?;
        if key != binding(outer) {
            return None;
        }
        let req = envelope::unpack(outer, &self.config, super::PATH)?;
        let member = self.pending.take(key)?;
        // The normal route checks the current revocation snapshot and
        // admission still resolves the participant from the primary.
        Some((req, member))
    }

    pub(crate) async fn answer(self, outer: Request) -> Outgoing {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
        let Ok(permit) = SLOTS.try_acquire() else {
            SHED.fetch_add(1, Ordering::Relaxed);
            return no();
        };
        let Some(req) =
            envelope::unpack(&outer, &self.config, super::PATH).filter(|_| outer.target == CHECK)
        else {
            return fallback();
        };
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        let verifier = self.verifier.clone();
        let participant = self.participant.clone();
        let (seeds, production, local) = (self.seeds, self.production, self.local);
        let conversations = self.conversations.clone();
        // Keep the permit until the work ends, even on disconnect. A verified
        // withdrawal is terminal before any shape, list or shutdown decision.
        enum Answer {
            Revoked,
            Decline,
            Accept(Option<Member>),
        }
        let check = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let classify = || {
                let auth = req.headers.get("authorization");
                if let Some(raw) = auth
                    && revocation::Checker::for_writer(participant.as_deref(), &verifier)
                        .refusal(raw, now)
                        .is_some()
                {
                    return Answer::Revoked;
                }
                let Ok((cid, _)) = eligible_request(&req, seeds, production, local) else {
                    return Answer::Decline;
                };
                let content = req.headers.get("content-type");
                if shutdown::is_stopping()
                    || !conversations.answers(&cid)
                    || !params::body_is_modelled(content, req.headers.get("content-encoding"))
                    || matches!(
                        params::parse_body(content, true, &req.body),
                        params::Body::Invalid
                    )
                {
                    return Answer::Decline;
                }
                let Some(raw) = auth else {
                    return Answer::Accept(None);
                };
                match verifier.verify_until(raw, &cid, now) {
                    Err(_) => Answer::Revoked,
                    Ok(Some((identity, expires))) => Answer::Accept(Some(Member {
                        identity,
                        conversation: cid,
                        credential: Sha256::digest(raw).into(),
                        checked: now,
                        expires,
                    })),
                    Ok(None) => Answer::Decline,
                }
            };
            (classify(), req)
        })
        .await;
        let member = match check {
            Ok((Answer::Revoked, req)) => return self.revoked(&outer, &req),
            Ok((Answer::Accept(None), _)) if self.first => None,
            Ok((Answer::Accept(Some(m)), _)) if !self.admins.contains(&m.identity.uid().0) => {
                Some(m)
            }
            _ => return fallback(),
        };
        let generation = binding(&outer);
        if shutdown::is_stopping() || !self.pending.remember(generation.clone(), member) {
            return fallback();
        }
        YES.fetch_add(1, Ordering::Relaxed);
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
            "X-Polis-Comment-Classify".into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_is_single_use_and_expires_even_if_a_reply_is_lost() {
        let pending = Pending::default();
        assert!(pending.remember("one".into(), None));
        assert!(!pending.remember("one".into(), None));
        assert!(pending.take("other").is_none());
        assert!(matches!(pending.take("one"), Some(None)));
        assert!(pending.take("one").is_none());
        for i in 0..256 {
            assert!(pending.remember(i.to_string(), None));
        }
        assert!(!pending.remember("full".into(), None));
        pending.0.lock().unwrap()[0].1 -= Duration::from_secs(2);
        assert!(pending.take("0").is_none());
        assert!(pending.remember("next".into(), None));
    }

    #[tokio::test]
    async fn a_classified_member_cannot_outlive_the_token_or_change_conversations() {
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let verifier =
            participant::Verifier::new(&rsa.public_key_to_pem().unwrap(), "test", "test").unwrap();
        let key =
            jsonwebtoken::EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
        let claims = serde_json::json!({"uid":1,"pid":0,"conversation_id":"2demo","sub":"anon:1",
            "iss":"test","aud":"test","iat":10,"exp":20,"anonymous_participant":true});
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
            &claims,
            &key,
        )
        .unwrap();
        let raw = format!("Bearer {token}");
        let (identity, expires) = verifier
            .verify_until(&raw, "2demo", 12)
            .ok()
            .flatten()
            .unwrap();
        let verified = Member {
            identity,
            expires,
            checked: 12,
            conversation: "2demo".into(),
            credential: Sha256::digest(&raw).into(),
        };
        MEMBER
            .scope(verified, async {
                let once = || panic!("already verified");
                assert!(member("2demo", 12, once).is_some());
                assert!(member("2demo", 19, once).is_some());
                assert!(member("2demo", 20, once).is_none());
                assert!(member("2demo", 11, once).is_none());
                assert!(member("2other", 12, once).is_none());
            })
            .await;
        assert!(member("2demo", 12, || None).is_none());
    }
}
