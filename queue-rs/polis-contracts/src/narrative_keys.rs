//! Narrative key custody: the sealed-key contract. An owner's model API key
//! (Anthropic first; OpenRouter behind the same type) is sealed on the owner's
//! own machine by the CLI, to the public half of an RSA_4096 key whose private
//! half never leaves AWS KMS (or, on a local stack, the narrative worker's own
//! key file). Polis receives and stores only the envelope below: the provider,
//! a four-character hint, which sealing key was used, and the ciphertext.
//!
//! Pure types and checks. Nothing on the server calls them yet: the routes
//! under [PATH] are not built, and the tables they will write are in a draft
//! migration (narrative_credentials, narrative_credential_events).
//!
//! What is sealed is [SealedDocument]: the key bound to its owner and its
//! credential id, because KMS allows no encryption context on an asymmetric
//! key. The worker that opens a blob checks that binding against the row
//! before it uses the key ([SealedDocument::check_binding]).
//!
//! No type here owns a secret. [SealedDocument] borrows the key from a buffer
//! the caller holds (and zeroes); its Debug never prints it.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One path, three methods: POST adds ([AddKeyRequest] -> [KeyRow]), GET lists
/// ([ListKeysResponse]), DELETE revokes ([RevokeKeyRequest] -> [KeyRow]).
pub const PATH: &str = "/api/v3/delphi/narrative/keys";
pub const MAX_BODY_BYTES: usize = 4096;
pub const MAX_ROWS: usize = 100;

/// The envelope's version. A new sealing scheme is a new version.
pub const ENVELOPE_VERSION: u32 = 1;
/// The sealed document's version (inside the ciphertext).
pub const DOCUMENT_VERSION: u32 = 1;
/// The KMS encryption algorithm: RSA-OAEP with SHA-256 for both the hash and
/// MGF1, and no label. The CLI seals with exactly this; KMS Decrypt is called
/// with EncryptionAlgorithm RSAES_OAEP_SHA_256.
pub const SCHEME: &str = "RSAES_OAEP_SHA_256";
/// The only key spec accepted: a KMS RSA_4096 key.
pub const KEY_BITS: usize = 4096;
/// An RSA_4096 ciphertext is exactly the modulus size.
pub const CIPHERTEXT_BYTES: usize = KEY_BITS / 8;
/// The most RSA_4096 with OAEP SHA-256 can seal: 512 - 2*32 - 2.
pub const MAX_DOCUMENT_BYTES: usize = CIPHERTEXT_BYTES - 2 * 32 - 2;
/// The hint is the key's last four characters, as the providers' consoles
/// show them. It is a label, never enough of a key to matter.
pub const HINT_CHARS: usize = 4;
/// A key's accepted length, in bytes of printable ASCII.
pub const MIN_SECRET_BYTES: usize = 20;
pub const MAX_SECRET_BYTES: usize = 256;
/// Bounds that match the draft migration's CHECKs.
pub const MAX_SEALING_KEY_REF: usize = 2048;
pub const MAX_CEILING_CENTS: u32 = i32::MAX as u32;

/// Credential status values the proposal names. The column is a shape, not a
/// closed list, so a reader keeps any lowercase status it does not know.
pub mod status {
    pub const ACTIVE: &str = "active";
    pub const REVOKED: &str = "revoked";
    /// The provider answered 401 or 403: the owner must replace the key.
    pub const DEAD: &str = "dead";
    /// The provider's own spend or credit limit was reached.
    pub const PAUSED_OUT_OF_FUNDS: &str = "paused_out_of_funds";
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Anthropic,
    OpenRouter,
}
impl Provider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenRouter => "openrouter",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "anthropic" => Some(Self::Anthropic),
            "openrouter" => Some(Self::OpenRouter),
            _ => None,
        }
    }
}

/// The bytes the CLI sends and the server stores (as narrative_credentials
/// provider, hint, sealing_key_ref and sealed). Every field but ciphertext is
/// a non-secret label.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SealedKeyEnvelope {
    /// [ENVELOPE_VERSION].
    pub v: u32,
    pub provider: Provider,
    /// The key's last [HINT_CHARS] characters.
    pub hint: String,
    /// Which public key sealed it: the KMS key id or ARN, or a local key's name.
    pub sealing_key_ref: String,
    /// [SCHEME].
    pub scheme: String,
    /// Standard base64 (with padding) of exactly [CIPHERTEXT_BYTES] bytes.
    pub ciphertext: String,
}

/// Why a check refused. Never carries any part of a key.
pub type Refusal = &'static str;

fn printable_no_space(s: &str) -> bool {
    s.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// The decoded length of standard, padded base64, or None if it is not that.
pub fn base64_decoded_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.is_empty() || !b.len().is_multiple_of(4) {
        return None;
    }
    let pad = b.iter().rev().take_while(|&&c| c == b'=').count();
    if pad > 2 {
        return None;
    }
    let body = &b[..b.len() - pad];
    if !body
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/')
    {
        return None;
    }
    Some(b.len() / 4 * 3 - pad)
}

/// A key's shape: printable ASCII with no space, quote or backslash (so it
/// never needs escaping in JSON), [MIN_SECRET_BYTES] to [MAX_SECRET_BYTES]
/// bytes. The refusal never quotes the key.
pub fn check_secret(secret: &str) -> Result<(), Refusal> {
    if secret.len() < MIN_SECRET_BYTES || secret.len() > MAX_SECRET_BYTES {
        return Err("The key must be 20 to 256 characters.");
    }
    if !printable_no_space(secret) || secret.contains(['"', '\\']) {
        return Err(
            "The key may hold only printable characters, with no spaces, quotes or backslashes.",
        );
    }
    Ok(())
}

/// The hint for a key whose shape [check_secret] accepted.
pub fn hint(secret: &str) -> String {
    let start = secret.len().saturating_sub(HINT_CHARS);
    secret[start..].to_owned()
}

/// A lowercase uuid in its 36-character form, as the CLI generates it.
pub fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

fn check_status(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl SealedKeyEnvelope {
    pub fn check(&self) -> Result<(), Refusal> {
        if self.v != ENVELOPE_VERSION {
            return Err("Unknown envelope version.");
        }
        let hint_len = self.hint.chars().count();
        if hint_len == 0 || hint_len > HINT_CHARS || !printable_no_space(&self.hint) {
            return Err("The hint must be one to four printable characters.");
        }
        if self.sealing_key_ref.is_empty()
            || self.sealing_key_ref.len() > MAX_SEALING_KEY_REF
            || !printable_no_space(&self.sealing_key_ref)
        {
            return Err("The sealing key reference must be 1 to 2048 printable characters.");
        }
        if self.scheme != SCHEME {
            return Err("Unknown sealing scheme.");
        }
        if base64_decoded_len(&self.ciphertext) != Some(CIPHERTEXT_BYTES) {
            return Err("The ciphertext must be standard base64 of exactly 512 bytes.");
        }
        Ok(())
    }
}

/// What is sealed: serialized as compact JSON in this field order, at most
/// [MAX_DOCUMENT_BYTES] bytes. Borrowed, so this type never owns the key.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SealedDocument<'a> {
    /// [DOCUMENT_VERSION].
    pub v: u32,
    pub provider: Provider,
    /// users.uid of the account that sealed it.
    pub owner_uid: i32,
    /// The credential id the CLI generated; also the row's primary key.
    pub credential_id: &'a str,
    /// The provider's API key. Never printed by Debug.
    pub secret: &'a str,
}
impl std::fmt::Debug for SealedDocument<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedDocument")
            .field("v", &self.v)
            .field("provider", &self.provider)
            .field("owner_uid", &self.owner_uid)
            .field("credential_id", &self.credential_id)
            .field("secret", &"..")
            .finish()
    }
}
impl<'a> SealedDocument<'a> {
    pub fn check(&self) -> Result<(), Refusal> {
        if self.v != DOCUMENT_VERSION {
            return Err("Unknown sealed document version.");
        }
        if self.owner_uid < 1 {
            return Err("The owner must be an account number from 1.");
        }
        if !is_uuid(self.credential_id) {
            return Err("The credential id must be a lowercase uuid.");
        }
        check_secret(self.secret)
    }
    /// Parse an opened document, borrowing the key from the caller's buffer.
    pub fn open(bytes: &'a [u8]) -> Result<Self, Refusal> {
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err("The sealed document is too long.");
        }
        let doc: Self =
            serde_json::from_slice(bytes).map_err(|_| "The sealed document is not readable.")?;
        doc.check()?;
        Ok(doc)
    }
    /// The worker's check after opening a blob: the document must name the
    /// row's owner, the row's credential id and the row's provider, so a blob
    /// moved from one row to another cannot be used.
    pub fn check_binding(
        &self,
        owner_uid: i32,
        credential_id: &str,
        provider: Provider,
    ) -> Result<(), Refusal> {
        if self.owner_uid != owner_uid
            || self.credential_id != credential_id
            || self.provider != provider
        {
            return Err("The sealed key belongs to another credential.");
        }
        Ok(())
    }
}

/// The provider-side limit, which is the owner's hard stop. It is required
/// wherever Polis can see it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderLimit {
    /// Anthropic. Spend limits are per workspace and a standard key cannot read
    /// them, so the owner confirms that the key is scoped to a workspace with a
    /// monthly spend limit.
    OwnerConfirmedWorkspaceLimit,
    /// OpenRouter. The key's own credit limit, read with that key from
    /// GET /api/v1/key before sealing. A key with no limit is refused.
    KeyCreditLimit {
        limit_cents: u64,
        /// daily, weekly or monthly; None when the limit never resets.
        reset: Option<String>,
    },
}

/// OpenRouter's GET /api/v1/key answer, read for its limit. Refuses a key
/// with no credit limit (limit null), or a limit that is not positive.
pub fn openrouter_key_limit(answer: &Value) -> Result<ProviderLimit, Refusal> {
    let data = answer
        .get("data")
        .filter(|d| d.is_object())
        .ok_or("OpenRouter's key answer was not readable.")?;
    let limit = match data.get("limit") {
        None | Some(Value::Null) => {
            return Err("This OpenRouter key has no credit limit. Polis accepts only a key with a credit limit: set one on the key at openrouter.ai, then try again.")
        }
        Some(v) => v.as_f64().ok_or("OpenRouter's key limit was not a number.")?,
    };
    if !limit.is_finite() || limit <= 0.0 || limit > 1e9 {
        return Err("This OpenRouter key's credit limit is not positive. Polis accepts only a key with a positive credit limit.");
    }
    let limit_cents = (limit * 100.0).floor() as u64;
    if limit_cents == 0 {
        return Err("This OpenRouter key's credit limit is under one cent.");
    }
    let reset = match data.get("limit_reset") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if check_reset(s) => Some(s.clone()),
        Some(_) => return Err("OpenRouter's limit reset was not daily, weekly or monthly."),
    };
    Ok(ProviderLimit::KeyCreditLimit { limit_cents, reset })
}

fn check_reset(s: &str) -> bool {
    matches!(s, "daily" | "weekly" | "monthly")
}

/// POST [PATH]. The server inserts one narrative_credentials row (status
/// active) and one 'added' event, and never reads the sealed blob back.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AddKeyRequest {
    /// The uuid the CLI generated; the same id is sealed inside the envelope.
    pub credential_id: String,
    pub envelope: SealedKeyEnvelope,
    /// Polis's own per-month ceiling for this key, chosen by the owner, in US
    /// cents. Not a guarantee: the provider's limit is the real stop.
    pub monthly_ceiling_cents: u32,
    pub provider_limit: ProviderLimit,
}
impl AddKeyRequest {
    pub fn check(&self) -> Result<(), Refusal> {
        if !is_uuid(&self.credential_id) {
            return Err("The credential id must be a lowercase uuid.");
        }
        self.envelope.check()?;
        if self.monthly_ceiling_cents == 0 || self.monthly_ceiling_cents > MAX_CEILING_CENTS {
            return Err("The monthly ceiling must be from one cent to 21474836.47 US dollars.");
        }
        match (self.envelope.provider, &self.provider_limit) {
            (Provider::Anthropic, ProviderLimit::OwnerConfirmedWorkspaceLimit) => Ok(()),
            (Provider::OpenRouter, ProviderLimit::KeyCreditLimit { limit_cents, reset })
                if *limit_cents > 0 && reset.as_deref().is_none_or(check_reset) =>
            {
                Ok(())
            }
            (Provider::OpenRouter, _) => {
                Err("An OpenRouter key is accepted only with its own credit limit.")
            }
            (Provider::Anthropic, _) => Err(
                "An Anthropic key is accepted only when its owner confirms a workspace spend limit.",
            ),
        }
    }
}

/// DELETE [PATH]. Sets the row to revoked and its sealed blob to NULL in one
/// statement, and writes a 'revoked' event. Backups keep the old blob until
/// they age out: revoking at the provider is the only revocation nobody at
/// Polis can undo.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevokeKeyRequest {
    pub credential_id: String,
}
impl RevokeKeyRequest {
    pub fn check(&self) -> Result<(), Refusal> {
        if !is_uuid(&self.credential_id) {
            return Err("The credential id must be a lowercase uuid.");
        }
        Ok(())
    }
}

/// One credential as the routes answer it. There is no sealed field: the
/// routes never read a blob back, and a reader refuses an answer carrying one.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KeyRow {
    pub credential_id: String,
    /// A provider this reader may not know yet is kept as text.
    pub provider: String,
    pub hint: String,
    pub status: String,
    pub monthly_ceiling_cents: u32,
    /// Milliseconds since the epoch, as every Polis timestamp.
    pub created_at: i64,
    pub status_at: i64,
}

/// Field names a key answer must never carry.
const SECRET_FIELDS: &[&str] = &["sealed", "ciphertext", "secret", "envelope", "key"];

impl KeyRow {
    pub fn check(&self) -> Result<(), Refusal> {
        let hint_len = self.hint.chars().count();
        if !is_uuid(&self.credential_id)
            || !check_status(&self.provider)
            || hint_len == 0
            || hint_len > HINT_CHARS
            || !printable_no_space(&self.hint)
            || !check_status(&self.status)
            || self.monthly_ceiling_cents == 0
            || self.monthly_ceiling_cents > MAX_CEILING_CENTS
        {
            return Err("The site's key row is incomplete.");
        }
        Ok(())
    }
    /// Read one row from a site's answer: refuses a row that carries a field
    /// named like a secret, or that fails [KeyRow::check].
    pub fn read(value: &Value) -> Result<Self, Refusal> {
        let object = value
            .as_object()
            .ok_or("The site's key row is incomplete.")?;
        if SECRET_FIELDS.iter().any(|f| object.contains_key(*f)) {
            return Err("The site sent key material back; Polis never reads a sealed key back.");
        }
        let row: Self = serde_json::from_value(value.clone())
            .map_err(|_| "The site's key row is incomplete.")?;
        row.check()?;
        Ok(row)
    }
}

/// GET [PATH]: the signed-in owner's own keys, newest first.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ListKeysResponse {
    pub keys: Vec<KeyRow>,
}
impl ListKeysResponse {
    pub fn read(value: &Value) -> Result<Self, Refusal> {
        let keys = value
            .get("keys")
            .and_then(Value::as_array)
            .ok_or("The site's key list is incomplete.")?;
        if keys.len() > MAX_ROWS {
            return Err("The site's key list is longer than any owner may hold.");
        }
        Ok(Self {
            keys: keys.iter().map(KeyRow::read).collect::<Result<_, _>>()?,
        })
    }
}

pub mod code {
    pub const BAD_REQUEST: &str = "polis_err_narrative_keys_bad_request";
    pub const AUTH_REQUIRED: &str = "polis_err_narrative_keys_auth_required";
    pub const NOT_PERMITTED: &str = "polis_err_narrative_keys_not_permitted";
    pub const UNKNOWN_SEALING_KEY: &str = "polis_err_narrative_keys_unknown_sealing_key";
    pub const NO_SUCH_KEY: &str = "polis_err_narrative_keys_no_such_key";
    pub const TOO_MANY_KEYS: &str = "polis_err_narrative_keys_too_many";
    pub const WRITE: &str = "polis_err_narrative_keys_write";
    pub const READ: &str = "polis_err_narrative_keys_read";
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0b6c5c8e-2f43-4c1d-9a51-3e7f2d9c1a04";
    // Made up; the shape of a key, not a key.
    const FAKE: &str = "sk-fixture-not-a-key-0000000000000000wxyz";

    fn ciphertext() -> String {
        // 512 bytes of base64: 170 groups of four, then one group with one pad.
        format!("{}AAA=", "AAAA".repeat(170))
    }
    fn envelope(provider: Provider) -> SealedKeyEnvelope {
        SealedKeyEnvelope {
            v: 1,
            provider,
            hint: "wxyz".into(),
            sealing_key_ref: "arn:aws:kms:us-east-1:000000000000:key/fixture".into(),
            scheme: SCHEME.into(),
            ciphertext: ciphertext(),
        }
    }
    fn request(provider: Provider, limit: ProviderLimit) -> AddKeyRequest {
        AddKeyRequest {
            credential_id: ID.into(),
            envelope: envelope(provider),
            monthly_ceiling_cents: 2000,
            provider_limit: limit,
        }
    }

    #[test]
    fn base64_lengths() {
        assert_eq!(base64_decoded_len(&ciphertext()), Some(512));
        assert_eq!(base64_decoded_len("AAAA"), Some(3));
        assert_eq!(base64_decoded_len("AA=="), Some(1));
        for bad in ["", "AAA", "A===", "AA-_", "AA A", "=AAA"] {
            assert_eq!(base64_decoded_len(bad), None, "{bad}");
        }
    }

    #[test]
    fn envelope_checks() {
        assert_eq!(envelope(Provider::Anthropic).check(), Ok(()));
        let mut e = envelope(Provider::Anthropic);
        e.v = 2;
        assert!(e.check().is_err());
        let mut e = envelope(Provider::Anthropic);
        e.hint = "vwxyz".into();
        assert!(e.check().is_err(), "a hint longer than four characters");
        let mut e = envelope(Provider::Anthropic);
        e.scheme = "RSAES_OAEP_SHA_1".into();
        assert!(e.check().is_err());
        let mut e = envelope(Provider::Anthropic);
        e.ciphertext = "AAAA".repeat(64);
        assert!(e.check().is_err(), "a 2048-bit ciphertext");
        let mut e = envelope(Provider::Anthropic);
        e.sealing_key_ref = String::new();
        assert!(e.check().is_err());
    }

    #[test]
    fn envelope_wire_names() {
        let v = serde_json::to_value(envelope(Provider::OpenRouter)).unwrap();
        assert_eq!(v["provider"], "openrouter");
        assert_eq!(v["v"], 1);
        assert_eq!(v["scheme"], "RSAES_OAEP_SHA_256");
        let mut extra = v.clone();
        extra["secret"] = json!("x");
        assert!(serde_json::from_value::<SealedKeyEnvelope>(extra).is_err());
    }

    #[test]
    fn provider_limit_rule() {
        let confirmed = ProviderLimit::OwnerConfirmedWorkspaceLimit;
        let credit = ProviderLimit::KeyCreditLimit {
            limit_cents: 1000,
            reset: Some("monthly".into()),
        };
        assert_eq!(
            request(Provider::Anthropic, confirmed.clone()).check(),
            Ok(())
        );
        assert_eq!(
            request(Provider::OpenRouter, credit.clone()).check(),
            Ok(())
        );
        assert!(request(Provider::OpenRouter, confirmed).check().is_err());
        assert!(request(Provider::Anthropic, credit).check().is_err());
        let zero = ProviderLimit::KeyCreditLimit {
            limit_cents: 0,
            reset: None,
        };
        assert!(request(Provider::OpenRouter, zero).check().is_err());
        let odd = ProviderLimit::KeyCreditLimit {
            limit_cents: 5,
            reset: Some("hourly".into()),
        };
        assert!(request(Provider::OpenRouter, odd).check().is_err());
    }

    #[test]
    fn openrouter_without_a_limit_is_refused() {
        for answer in [
            json!({"data":{"label":"x","limit":null,"usage":0}}),
            json!({"data":{"label":"x","usage":0}}),
            json!({"data":{"limit":0}}),
            json!({"data":{"limit":-5}}),
            json!({"data":{"limit":"10"}}),
            json!({"data":{"limit":0.001}}),
            json!({"limit":10}),
        ] {
            assert!(openrouter_key_limit(&answer).is_err(), "{answer}");
        }
        assert_eq!(
            openrouter_key_limit(
                &json!({"data":{"limit":12.5,"limit_reset":"monthly","limit_remaining":3}})
            ),
            Ok(ProviderLimit::KeyCreditLimit {
                limit_cents: 1250,
                reset: Some("monthly".into())
            })
        );
        assert_eq!(
            openrouter_key_limit(&json!({"data":{"limit":10}})),
            Ok(ProviderLimit::KeyCreditLimit {
                limit_cents: 1000,
                reset: None
            })
        );
        assert!(
            openrouter_key_limit(&json!({"data":{"limit":10,"limit_reset":"yearly"}})).is_err()
        );
    }

    #[test]
    fn provider_limit_wire() {
        let v = serde_json::to_value(ProviderLimit::KeyCreditLimit {
            limit_cents: 1000,
            reset: None,
        })
        .unwrap();
        assert_eq!(
            v,
            json!({"kind":"key_credit_limit","limit_cents":1000,"reset":null})
        );
        assert_eq!(
            serde_json::to_value(ProviderLimit::OwnerConfirmedWorkspaceLimit).unwrap(),
            json!({"kind":"owner_confirmed_workspace_limit"})
        );
    }

    #[test]
    fn secret_shape_and_hint() {
        assert_eq!(check_secret(FAKE), Ok(()));
        assert_eq!(hint(FAKE), "wxyz");
        for bad in [
            "short",
            "has a space in it 0000000",
            "quote\"0000000000000000000",
            "back\\slash000000000000000",
            "tab\there0000000000000000",
        ] {
            let refusal = check_secret(bad).unwrap_err();
            assert!(!refusal.contains(bad), "{refusal}");
        }
        assert!(check_secret(&"k".repeat(257)).is_err());
    }

    #[test]
    fn sealed_document_round_trip_and_binding() {
        let doc = SealedDocument {
            v: 1,
            provider: Provider::Anthropic,
            owner_uid: 42,
            credential_id: ID,
            secret: FAKE,
        };
        let bytes = serde_json::to_vec(&doc).unwrap();
        assert!(bytes.len() <= MAX_DOCUMENT_BYTES);
        assert!(
            bytes.starts_with(br#"{"v":1,"provider":"anthropic","owner_uid":42,"credential_id":"#)
        );
        let opened = SealedDocument::open(&bytes).unwrap();
        assert_eq!(opened, doc);
        assert_eq!(opened.check_binding(42, ID, Provider::Anthropic), Ok(()));
        assert!(opened.check_binding(43, ID, Provider::Anthropic).is_err());
        assert!(opened
            .check_binding(
                42,
                "0b6c5c8e-2f43-4c1d-9a51-3e7f2d9c1a05",
                Provider::Anthropic
            )
            .is_err());
        assert!(opened.check_binding(42, ID, Provider::OpenRouter).is_err());
        let debug = format!("{opened:?}");
        assert!(!debug.contains(FAKE), "{debug}");
        assert!(debug.contains(r#"secret: "..""#), "{debug}");
        assert!(SealedDocument::open(br#"{"v":1}"#).is_err());
        assert!(SealedDocument::open(&[b' '; MAX_DOCUMENT_BYTES + 1]).is_err());
    }

    #[test]
    fn a_key_row_with_key_material_is_refused() {
        let row = json!({"credential_id":ID,"provider":"anthropic","hint":"wxyz","status":"active",
            "monthly_ceiling_cents":2000,"created_at":1,"status_at":1});
        assert!(KeyRow::read(&row).is_ok());
        for field in SECRET_FIELDS {
            let mut bad = row.clone();
            bad[*field] = json!("AAAA");
            assert!(KeyRow::read(&bad).is_err(), "{field}");
        }
        let mut later = row.clone();
        later["last_used_at"] = json!(5);
        assert!(
            KeyRow::read(&later).is_ok(),
            "a later non-secret field is kept out, not refused"
        );
        let list = json!({"keys":[row.clone(), row]});
        assert_eq!(ListKeysResponse::read(&list).unwrap().keys.len(), 2);
        assert!(ListKeysResponse::read(&json!({"rows":[]})).is_err());
    }

    #[test]
    fn uuid_shape() {
        assert!(is_uuid(ID));
        assert!(!is_uuid(&ID.to_uppercase()));
        assert!(!is_uuid(&ID[1..]));
    }
}
