//! What names a chain of stored routing weights, and the notification that
//! says a chain has a new result.
//!
//! A routing-weights job's results are kept per chain: one conversation, one
//! served math label and one rule. Its key is the SHA-256 of that identity
//! written as canonical JSON (keys sorted, no whitespace), so the job that
//! writes a result and the program that loads it name the chain alike from
//! the same three facts. When a job's result has committed, the job sends
//! one `NOTIFY` on `NOTIFY_CHANNEL` whose payload names the queue's
//! environment, the conversation's internal id and the chain key; a loader
//! that `LISTEN`s takes it as a hint to read that chain once. The payload
//! carries no participant, no comment and no weight.
//!
//! Pure: no clock, no file, no network, no environment.

use crate::stored::rule_text_digest;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The schema of a chain's identity, whose SHA-256 is its chain key.
pub const CHAIN_SCHEMA: &str = "polis-math.routing-chain/1";
/// The computed kind of a routing-weights job, as its chain record names it.
pub const ROUTING_WEIGHTS_KIND: &str = "routing_weights";
/// The channel a routing-weights job notifies once its result has committed.
pub const NOTIFY_CHANNEL: &str = "polis_routing_weights_v1";
/// The schema the notification's payload names.
pub const NOTIFY_SCHEMA: &str = "polis-routing-weights/1";
/// The longest payload a loader reads; a longer one is not a notice.
pub const MAX_NOTIFY_PAYLOAD: usize = 512;

/// A chain's key: 32 bytes, written as 64 lowercase hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChainKey([u8; 32]);

impl ChainKey {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
    /// Reads 64 lowercase hex; anything else is `None`.
    pub fn parse_hex(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (slot, [hi, lo]) in out.iter_mut().zip(pairs) {
            *slot = (nibble(*hi)? << 4) | nibble(*lo)?;
        }
        Some(Self(out))
    }
    /// The key as 64 lowercase hex.
    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// Lowercase hex of any bytes.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        for n in [b >> 4, b & 0x0f] {
            if let Some(d) = DIGITS.get(usize::from(n)) {
                out.push(char::from(*d));
            }
        }
    }
    out
}

/// A JSON string with only the escapes JSON requires, as the routing job's
/// canonical JSON writes it.
fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                out.push_str(&hex(&[c as u8]));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The canonical identity of a routing-weights chain: the conversation, the
/// served math label, the kind and the rule's digest (the SHA-256 of the
/// rule's canonical text), with the keys in byte order and no whitespace.
pub fn chain_identity(zid: i32, math_env: &str, rule_digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(160 + math_env.len());
    out.push_str("{\"kind\":");
    json_str(ROUTING_WEIGHTS_KIND, &mut out);
    out.push_str(",\"math_env\":");
    json_str(math_env, &mut out);
    out.push_str(",\"rule_sha256\":");
    json_str(&hex(rule_digest), &mut out);
    out.push_str(",\"schema\":");
    json_str(CHAIN_SCHEMA, &mut out);
    out.push_str(",\"zid\":");
    out.push_str(&zid.to_string());
    out.push('}');
    out
}

/// A routing-weights chain's key: the SHA-256 of `chain_identity`.
///
/// The one definition. The job that writes a chain's results names the
/// chain with this function, and the loader that reads them names it with
/// this function; neither keeps a copy of its own, so the two can never name
/// one chain differently. Its vectors are pinned in this crate's tests.
pub fn routing_chain_key(zid: i32, math_env: &str, rule_digest: &[u8; 32]) -> ChainKey {
    ChainKey(Sha256::digest(chain_identity(zid, math_env, rule_digest).as_bytes()).into())
}

/// The chain key of a rule given by its canonical text.
pub fn routing_chain_key_of_rule_text(zid: i32, math_env: &str, rule_text: &str) -> ChainKey {
    routing_chain_key(zid, math_env, &rule_text_digest(rule_text))
}

/// A chain's state as its record holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainState {
    Active,
    Stopped,
    Superseded,
}

impl ChainState {
    /// Reads the record's text; anything else is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "stopped" => Some(Self::Stopped),
            "superseded" => Some(Self::Superseded),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stopped => "stopped",
            Self::Superseded => "superseded",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    schema_version: String,
    env: String,
    zid: i32,
    chain_key: String,
}

/// A notification that a chain has a new result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub env: String,
    pub zid: i32,
    pub chain_key: ChainKey,
}

impl Notice {
    /// The payload the job sends: one JSON object, its fields in a fixed
    /// order. `None` when it would be longer than `MAX_NOTIFY_PAYLOAD`
    /// (an environment name too long, or written with many escapes), so a
    /// payload no loader would read is never made: the sender refuses it
    /// where it is made, instead of the reader dropping it silently.
    pub fn payload(&self) -> Option<String> {
        let p = Payload {
            schema_version: NOTIFY_SCHEMA.to_owned(),
            env: self.env.clone(),
            zid: self.zid,
            chain_key: self.chain_key.to_hex(),
        };
        let text = serde_json::to_string(&p).ok()?;
        (text.len() <= MAX_NOTIFY_PAYLOAD).then_some(text)
    }

    /// Reads a payload. `None` for anything that is not exactly a notice of
    /// this schema: a longer payload, another schema, an unknown field, a
    /// malformed chain key.
    pub fn parse(payload: &str) -> Option<Self> {
        if payload.len() > MAX_NOTIFY_PAYLOAD {
            return None;
        }
        let p: Payload = serde_json::from_str(payload).ok()?;
        if p.schema_version != NOTIFY_SCHEMA {
            return None;
        }
        Some(Self {
            env: p.env,
            zid: p.zid,
            chain_key: ChainKey::parse_hex(&p.chain_key)?,
        })
    }
}
