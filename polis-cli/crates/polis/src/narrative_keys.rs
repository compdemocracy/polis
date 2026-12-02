//! `polis delphi key add | list | revoke`: hand Polis a model API key for
//! narratives without Polis, or anything between, ever seeing it.
//!
//! `add` reads the key without echo (a hidden prompt, or standard input when
//! piped; never an argument), checks it with the provider directly from this
//! machine, seals it here to the site's pinned RSA_4096 public key with
//! RSA-OAEP SHA-256 (the KMS algorithm RSAES_OAEP_SHA_256), zeroes the
//! plaintext, and sends only the envelope (polis_contracts::narrative_keys).
//! The public key comes from configuration (shipped for pol.is, profiles.json
//! for another site), never from the site, so a compromised web box cannot hand
//! out a key of its own. A site with no sealing key configured does not accept
//! keys: the command stops before reading anything.
//!
//! Anthropic: spend limits are per workspace and a standard key cannot read
//! them, so the owner is walked through a capped workspace and a key scoped to
//! it, and confirms. OpenRouter: the key's own credit limit is read with the
//! key, and a key with no limit is refused.
//!
//! Not live yet: no site serves the key routes, and pol.is ships no sealing key.
use crate::{client, delphi_access::iso_utc, profiles, str_arg};
use base64::Engine;
use clap::ArgMatches;
use polis_contracts::{
    narrative_keys::{
        self as contract, check_secret, AddKeyRequest, KeyRow, ListKeysResponse, Provider,
        ProviderLimit, RevokeKeyRequest, SealedDocument, SealedKeyEnvelope, CIPHERTEXT_BYTES,
        DOCUMENT_VERSION, ENVELOPE_VERSION, KEY_BITS, MAX_DOCUMENT_BYTES, MAX_SECRET_BYTES, PATH,
        SCHEME,
    },
    Error, Result,
};
use rsa::{pkcs8::DecodePublicKey, traits::PublicKeyParts, BigUint, Oaep, RsaPublicKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use zeroize::Zeroizing;

const PROVIDER_ONLY_REVOCATION: &str = "Revoking the key at the provider is the only revocation that nobody at Polis can undo; database backups keep the sealed copy until they age out.";

/// The site's pinned public key, ready to seal to.
pub struct SealingKey {
    key: RsaPublicKey,
    key_ref: String,
    /// sha256: of the SubjectPublicKeyInfo DER, for the owner to compare.
    pub fingerprint: String,
}

fn not_live(message: &str) -> Error {
    let mut e = Error::new(
        "capability_unavailable",
        message,
        "Narrative key custody is not live on this site yet. Nothing was read or sent.",
        8,
    );
    e.outcome = "not_sent";
    e
}

fn refused(code: &'static str, message: impl Into<String>, action: &'static str) -> Error {
    let mut e = Error::new(code, message, action, 4);
    e.outcome = "rejected";
    e
}

/// Parse a site's sealing configuration: base64 SubjectPublicKeyInfo DER of
/// an RSA_4096 key with exponent 65537, and the KMS key id or local name it is
/// recorded under.
pub fn sealing_key(config: &profiles::SealingConfig) -> Result<SealingKey> {
    let broken = || {
        Error::new(
            "sealing_key_invalid",
            "This site's configured sealing key is not an RSA_4096 public key.",
            "Correct the sealing entry in profiles.json; nothing was read or sent.",
            2,
        )
    };
    let der = base64::engine::general_purpose::STANDARD
        .decode(config.public_key.trim())
        .map_err(|_| broken())?;
    let key = RsaPublicKey::from_public_key_der(&der).map_err(|_| broken())?;
    if key.size() * 8 != KEY_BITS || key.e() != &BigUint::from(65_537u32) {
        return Err(broken());
    }
    if config.key_ref.is_empty()
        || config.key_ref.len() > contract::MAX_SEALING_KEY_REF
        || !config.key_ref.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(broken());
    }
    let digest = Sha256::digest(&der);
    let fingerprint = format!(
        "sha256:{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    Ok(SealingKey {
        key,
        key_ref: config.key_ref.clone(),
        fingerprint,
    })
}

/// Seal one document. The serialized plaintext lives only in a buffer that is
/// zeroed when this returns; the result is standard base64 of 512 bytes.
pub fn seal(key: &SealingKey, doc: &SealedDocument) -> Result<String> {
    doc.check().map_err(Error::input)?;
    // Sized up front so writing never reallocates and leaves a copy behind.
    let mut plain = Zeroizing::new(Vec::with_capacity(MAX_DOCUMENT_BYTES + 64));
    serde_json::to_writer(&mut *plain, doc).map_err(|_| Error::input("Cannot seal the key."))?;
    if plain.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::input("The key is too long to seal."));
    }
    let sealed = key
        .key
        .encrypt(&mut rand_core::OsRng, Oaep::new::<Sha256>(), &plain)
        .map_err(|_| Error::input("Cannot seal the key."))?;
    if sealed.len() != CIPHERTEXT_BYTES {
        return Err(Error::input("Cannot seal the key."));
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(sealed))
}

/// A US-dollar amount with at most two decimals, as cents. Never echoes input.
pub fn ceiling_cents(raw: &str) -> Result<u32> {
    let bad = || {
        Error::input("--monthly-ceiling is US dollars, from 0.01, with at most two decimals (for example 20 or 12.50).")
    };
    let (whole, frac) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || whole.len() > 8
        || frac.len() > 2
        || (raw.contains('.') && frac.is_empty())
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let cents = whole.parse::<u64>().map_err(|_| bad())? * 100
        + format!("{frac:0<2}").parse::<u64>().map_err(|_| bad())?;
    u32::try_from(cents)
        .ok()
        .filter(|c| *c >= 1 && *c <= contract::MAX_CEILING_CENTS)
        .ok_or_else(bad)
}

/// Hidden terminal input: echo off, newline still shown, restored on drop.
struct EchoOff {
    saved: libc::termios,
}
impl EchoOff {
    fn new() -> Option<Self> {
        // SAFETY: tcgetattr/tcsetattr on standard input with a termios we own.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return None;
            }
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            quiet.c_lflag |= libc::ECHONL;
            if libc::tcsetattr(0, libc::TCSAFLUSH, &quiet) != 0 {
                return None;
            }
            Some(Self { saved })
        }
    }
}
impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: restores the attributes read in new().
        unsafe {
            libc::tcsetattr(0, libc::TCSAFLUSH, &self.saved);
        }
    }
}

fn stdin_is_terminal() -> bool {
    // SAFETY: isatty on a file descriptor number.
    unsafe { libc::isatty(0) == 1 }
}

/// Read the key from standard input into a fixed, zeroed-on-drop buffer: one
/// line from a terminal (echo off), or the whole of a pipe, which must hold the
/// key alone. Messages never quote what was read.
pub fn read_key(source: &mut dyn Read, terminal: bool) -> Result<Zeroizing<String>> {
    let limit = MAX_SECRET_BYTES + 2;
    let mut buf = Zeroizing::new(vec![0u8; limit + 1]);
    let mut n = 0;
    loop {
        if n > limit {
            return Err(Error::input("The key is longer than 256 characters."));
        }
        let step = if terminal { 1 } else { limit + 1 - n };
        match source.read(&mut buf[n..n + step]) {
            Ok(0) => break,
            Ok(k) => {
                n += k;
                if terminal && buf[n - 1] == b'\n' {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Error::input("Cannot read the key from standard input.")),
        }
    }
    let mut end = n;
    if end > 0 && buf[end - 1] == b'\n' {
        end -= 1;
        if end > 0 && buf[end - 1] == b'\r' {
            end -= 1;
        }
    }
    if end == 0 {
        return Err(Error::input(
            "No key was given. Paste it at the prompt, or pipe it on standard input.",
        ));
    }
    if buf[..end].contains(&b'\n') {
        return Err(Error::input(
            "Standard input must hold the key alone, on one line.",
        ));
    }
    let text = std::str::from_utf8(&buf[..end])
        .map_err(|_| Error::input("The key must be plain text."))?;
    check_secret(text).map_err(Error::input)?;
    let mut key = Zeroizing::new(String::with_capacity(end));
    key.push_str(text);
    Ok(key)
}

fn provider_base(provider: Provider) -> String {
    // Test builds only: a loopback fixture stands in for the provider.
    #[cfg(feature = "provider-fixture")]
    if let Ok(url) = std::env::var("POLIS_PROVIDER_FIXTURE_URL") {
        if url.starts_with("http://127.0.0.1:") {
            return url.trim_end_matches('/').to_owned();
        }
    }
    match provider {
        Provider::Anthropic => "https://api.anthropic.com".into(),
        Provider::OpenRouter => "https://openrouter.ai".into(),
    }
}

/// Ask the provider, with the key, whether it works; for OpenRouter, read its
/// credit limit. Only the HTTP status and, for OpenRouter, the limit fields are
/// kept: no response text and no header is ever printed.
fn verify(provider: Provider, secret: &str, timeout: u64) -> Result<Option<ProviderLimit>> {
    let http = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Error::input("Cannot prepare the provider check."))?;
    let name = match provider {
        Provider::Anthropic => "Anthropic",
        Provider::OpenRouter => "OpenRouter",
    };
    let (url, header, value) = match provider {
        Provider::Anthropic => (
            format!("{}/v1/models?limit=1", provider_base(provider)),
            "x-api-key",
            Zeroizing::new(secret.to_owned()),
        ),
        Provider::OpenRouter => (
            format!("{}/api/v1/key", provider_base(provider)),
            "authorization",
            Zeroizing::new(format!("Bearer {secret}")),
        ),
    };
    let mut credential = reqwest::header::HeaderValue::from_str(&value)
        .map_err(|_| Error::input("The key holds a character no provider accepts."))?;
    credential.set_sensitive(true);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(header, credential);
    if provider == Provider::Anthropic {
        headers.insert(
            "anthropic-version",
            reqwest::header::HeaderValue::from_static("2023-06-01"),
        );
    }
    let response = http.get(url).headers(headers).send().map_err(|_| {
        let mut e = Error::new(
            "provider_unreachable",
            format!("Could not reach {name} to check the key."),
            "Check the connection and run the command again; nothing was sent to Polis.",
            1,
        );
        e.retryable = true;
        e
    })?;
    let status = response.status().as_u16();
    match status {
        200 => {}
        401 => return Err(refused(
            "provider_key_rejected",
            format!("{name} refused this key (HTTP 401): it is malformed, revoked or expired."),
            "Make a new key at the provider and run the command again; nothing was sent to Polis.",
        )),
        403 => {
            return Err(refused(
                "provider_key_forbidden",
                format!("{name} says this key lacks permission (HTTP 403)."),
                "Check the key's permissions at the provider; nothing was sent to Polis.",
            ))
        }
        _ => {
            let mut e = Error::new(
                "provider_unavailable",
                format!("{name} could not check the key (HTTP {status})."),
                "Run the command again later; nothing was sent to Polis.",
                1,
            );
            e.retryable = true;
            return Err(e);
        }
    }
    if provider == Provider::Anthropic {
        return Ok(None);
    }
    let mut body = Vec::new();
    response
        .take(64 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| Error::input("OpenRouter's key answer was not readable."))?;
    let answer: Value = serde_json::from_slice(&body)
        .ok()
        .filter(|_| body.len() <= 64 * 1024)
        .ok_or_else(|| Error::input("OpenRouter's key answer was not readable."))?;
    contract::openrouter_key_limit(&answer)
        .map(Some)
        .map_err(|why| {
            let mut e = Error::new(
                "provider_limit_required",
                why,
                "Make an OpenRouter key with a credit limit (openrouter.ai, Keys: Credit limit, with a monthly reset) and run the command again; nothing was sent to Polis.",
                2,
            );
            e.outcome = "rejected";
            e
        })
}

const ANTHROPIC_STEPS: &str = "Before you paste an Anthropic key, make one that can only spend what you choose:\n  1. In the Claude Console (platform.claude.com), Settings, Workspaces: create a workspace for Polis.\n  2. In that workspace's Limits, set a monthly spend limit. That limit is your hard stop: Polis cannot read it, and Polis never pays for or tops up your use.\n  3. In API keys, create a key in that workspace (an expiry date is a good idea; it cannot be changed later).\nPolis uses the key only for narratives on conversations you own, on models it has evaluated, within the monthly ceiling you give here.\n";
const OPENROUTER_STEPS: &str = "Before you paste an OpenRouter key, give it a credit limit (openrouter.ai, Keys: Credit limit, ideally with a monthly reset). Polis reads that limit with the key and refuses a key without one. Polis never pays for or tops up your use.\n";

fn confirm_workspace_limit(m: &ArgMatches, interactive: bool) -> Result<()> {
    if m.get_flag("workspace-limit-confirmed") {
        return Ok(());
    }
    let required = || {
        Error::input("Confirm that the Anthropic key is scoped to a workspace with a monthly spend limit: answer yes at the prompt, or pass --workspace-limit-confirmed.")
    };
    if !interactive {
        return Err(required());
    }
    eprint!("Is this key scoped to a Polis workspace with a monthly spend limit? Type yes to continue: ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|_| required())?;
    if answer.trim().eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err(required())
    }
}

/// Core dumps could hold the key: none while this process holds one.
fn no_core_dumps() {
    let zero = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit with a valid struct; failure leaves the old limit.
    unsafe {
        libc::setrlimit(libc::RLIMIT_CORE, &zero);
    }
}

fn route_off() -> Error {
    not_live("This site does not accept model keys yet.")
}

fn incomplete() -> Error {
    let mut e = Error::new(
        "invalid_response",
        "The site returned an incomplete answer about model keys.",
        "Run polis delphi key list to read what is stored; nothing was assumed.",
        1,
    );
    e.outcome = "rejected";
    e
}

/// The site's refusal onto the CLI's exits, as polis delphi access does.
fn refine(mut e: Error, write: bool) -> Error {
    let status = e.upstream.get("status").and_then(Value::as_u64);
    let ours = e
        .upstream
        .get("code")
        .and_then(Value::as_str)
        .is_some_and(|c| c.starts_with("polis_err_narrative_keys_"));
    match status {
        Some(404) if !ours => return route_off(),
        Some(401) => {
            e.exit = 3;
            e.outcome = "rejected";
        }
        Some(400..=499) if status != Some(429) => {
            e.exit = 4;
            e.outcome = "rejected";
        }
        Some(500..=599) if !write => {
            e.exit = 1;
            e.outcome = "rejected";
        }
        _ => {
            if write {
                e.exit = 7;
                e.outcome = "unknown";
                e.action = "Run polis delphi key list to see whether the change was stored before running it again.";
            }
        }
    }
    e
}

fn owner_uid(c: &polis_client::Client) -> Result<i32> {
    let user = c.request("GET", "/api/v3/users", &[], None, false)?;
    user.get("uid")
        .and_then(Value::as_i64)
        .and_then(|uid| i32::try_from(uid).ok())
        .filter(|uid| *uid >= 1)
        .ok_or_else(|| {
            let mut e = Error::new(
                "invalid_response",
                "The site did not say which account is signed in.",
                "Run polis auth status; nothing was read or sent.",
                1,
            );
            e.outcome = "not_sent";
            e
        })
}

pub fn execute(
    path: &str,
    m: &ArgMatches,
    config: &profiles::Config,
    site: &str,
    timeout: u64,
    interactive: bool,
) -> Result<Value> {
    match path {
        "delphi key add" => add(m, config, site, timeout, interactive),
        "delphi key list" => {
            let c = client(config, site, timeout, true)?;
            let value = c
                .request("GET", PATH, &[], None, false)
                .map_err(|e| refine(e, false))?;
            let list = ListKeysResponse::read(&value).map_err(|_| incomplete())?;
            serde_json::to_value(&list).map_err(|_| incomplete())
        }
        "delphi key revoke" => {
            let request = RevokeKeyRequest {
                credential_id: str_arg(m, "credential-id").to_owned(),
            };
            request.check().map_err(Error::input)?;
            let body = serde_json::to_value(&request)
                .map_err(|_| Error::input("Cannot encode the request."))?;
            let c = client(config, site, timeout, true)?;
            let value = c
                .request("DELETE", PATH, &[], Some(body), true)
                .map_err(|e| refine(e, true))?;
            let row = KeyRow::read(&value).map_err(|_| incomplete())?;
            if row.credential_id != request.credential_id || row.status != contract::status::REVOKED
            {
                return Err(incomplete());
            }
            let mut out = serde_json::to_value(&row).map_err(|_| incomplete())?;
            out["note"] = json!(PROVIDER_ONLY_REVOCATION);
            Ok(out)
        }
        _ => unreachable!(),
    }
}

fn add(
    m: &ArgMatches,
    config: &profiles::Config,
    site: &str,
    timeout: u64,
    interactive: bool,
) -> Result<Value> {
    // Every check that needs no key runs before the key is read.
    let provider = Provider::parse(str_arg(m, "provider"))
        .ok_or_else(|| Error::input("--provider is anthropic or openrouter."))?;
    let monthly_ceiling_cents = ceiling_cents(str_arg(m, "monthly-ceiling"))?;
    let sealing = config.sealing(site).ok_or_else(|| {
        not_live("This site has no sealing key configured, so it does not accept model keys yet.")
    })?;
    let sealing = sealing_key(&sealing)?;
    no_core_dumps();
    let terminal = stdin_is_terminal();
    if terminal && !interactive {
        return Err(Error::input(
            "With --no-interactive, pipe the key on standard input.",
        ));
    }
    let c = client(config, site, timeout, true)?;
    let uid = owner_uid(&c)?;
    eprint!(
        "{}",
        match provider {
            Provider::Anthropic => ANTHROPIC_STEPS,
            Provider::OpenRouter => OPENROUTER_STEPS,
        }
    );
    eprintln!(
        "The key is sealed on this machine to the site's key {} ({}) and only the sealed copy is sent.",
        sealing.key_ref, sealing.fingerprint
    );
    if provider == Provider::Anthropic {
        confirm_workspace_limit(m, terminal)?;
    }
    let secret = {
        let mut stdin = std::io::stdin().lock();
        if terminal {
            eprint!("Paste the key (input hidden): ");
            let _ = std::io::stderr().flush();
            let _echo = EchoOff::new();
            read_key(&mut stdin, true)?
        } else {
            read_key(&mut stdin, false)?
        }
    };
    let limit = verify(provider, &secret, timeout)?;
    let provider_limit = limit.unwrap_or(ProviderLimit::OwnerConfirmedWorkspaceLimit);
    let credential_id = uuid::Uuid::new_v4().to_string();
    let hint = contract::hint(&secret);
    let ciphertext = seal(
        &sealing,
        &SealedDocument {
            v: DOCUMENT_VERSION,
            provider,
            owner_uid: uid,
            credential_id: &credential_id,
            secret: &secret,
        },
    )?;
    // The plaintext is zeroed here, before anything is sent to the site.
    drop(secret);
    let request = AddKeyRequest {
        credential_id: credential_id.clone(),
        envelope: SealedKeyEnvelope {
            v: ENVELOPE_VERSION,
            provider,
            hint: hint.clone(),
            sealing_key_ref: sealing.key_ref.clone(),
            scheme: SCHEME.into(),
            ciphertext,
        },
        monthly_ceiling_cents,
        provider_limit,
    };
    request.check().map_err(Error::input)?;
    let body =
        serde_json::to_value(&request).map_err(|_| Error::input("Cannot encode the request."))?;
    let value = c
        .request("POST", PATH, &[], Some(body), true)
        .map_err(|e| refine(e, true))?;
    let row = KeyRow::read(&value).map_err(|_| incomplete())?;
    if row.credential_id != credential_id
        || row.hint != hint
        || row.provider != provider.as_str()
        || row.status != contract::status::ACTIVE
    {
        return Err(incomplete());
    }
    let mut out = serde_json::to_value(&row).map_err(|_| incomplete())?;
    out["sealing_key_ref"] = json!(sealing.key_ref);
    out["sealing_key_fingerprint"] = json!(sealing.fingerprint);
    out["note"] = json!(PROVIDER_ONLY_REVOCATION);
    Ok(out)
}

fn dollars(cents: u64) -> String {
    let mut out = String::from("$");
    out.push_str(&format!("{}.{:02}", cents / 100, cents % 100));
    out
}

/// Human output for add, list and revoke; the value is what execute returned.
pub fn text(action: &str, value: &Value) -> String {
    let row_line = |r: &KeyRow| {
        format!(
            "{}  {}  ...{}  {}  {}/month  added {}",
            r.credential_id,
            r.provider,
            r.hint,
            r.status,
            dollars(u64::from(r.monthly_ceiling_cents)),
            iso_utc(r.created_at)
        )
    };
    if action == "list" {
        let Ok(list) = serde_json::from_value::<ListKeysResponse>(value.clone()) else {
            return String::new();
        };
        let mut out = String::new();
        for r in &list.keys {
            out.push_str(&row_line(r));
            out.push('\n');
        }
        let n = list.keys.len();
        out.push_str(&format!("{n} key{}\n", if n == 1 { "" } else { "s" }));
        return out;
    }
    let Ok(row) = serde_json::from_value::<KeyRow>(value.clone()) else {
        return String::new();
    };
    let head = if action == "add" {
        "Sealed and stored. Polis holds only the sealed copy."
    } else {
        "Revoked. Polis no longer holds the sealed copy."
    };
    format!(
        "{head}\n{}\n{}\n",
        row_line(&row),
        value["note"].as_str().unwrap_or(PROVIDER_ONLY_REVOCATION)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{pkcs8::EncodePublicKey, RsaPrivateKey};
    use std::sync::OnceLock;

    // Made up: the shape of a key, never a key.
    const FAKE: &str = "sk-fixture-not-a-real-key-0000000000000000-wxyz";
    const ID: &str = "0b6c5c8e-2f43-4c1d-9a51-3e7f2d9c1a04";

    fn pair() -> &'static (RsaPrivateKey, profiles::SealingConfig) {
        static PAIR: OnceLock<(RsaPrivateKey, profiles::SealingConfig)> = OnceLock::new();
        PAIR.get_or_init(|| {
            let private = RsaPrivateKey::new(&mut rand_core::OsRng, KEY_BITS).unwrap();
            let der = private.to_public_key().to_public_key_der().unwrap();
            let config = profiles::SealingConfig {
                key_ref: "local:fixture".into(),
                public_key: base64::engine::general_purpose::STANDARD.encode(der.as_bytes()),
            };
            (private, config)
        })
    }

    fn doc(secret: &str) -> SealedDocument<'_> {
        SealedDocument {
            v: 1,
            provider: Provider::Anthropic,
            owner_uid: 42,
            credential_id: ID,
            secret,
        }
    }

    #[test]
    fn sealing_round_trips_with_a_test_key_pair() {
        let (private, config) = pair();
        let key = sealing_key(config).unwrap();
        assert!(key.fingerprint.starts_with("sha256:") && key.fingerprint.len() == 71);
        let sealed = seal(&key, &doc(FAKE)).unwrap();
        assert!(!sealed.contains(FAKE));
        assert_eq!(
            contract::base64_decoded_len(&sealed),
            Some(CIPHERTEXT_BYTES)
        );
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&sealed)
            .unwrap();
        let opened = Zeroizing::new(private.decrypt(Oaep::new::<Sha256>(), &bytes).unwrap());
        let read = SealedDocument::open(&opened).unwrap();
        assert_eq!(read, doc(FAKE));
        assert_eq!(read.check_binding(42, ID, Provider::Anthropic), Ok(()));
        // OAEP is randomized: the same key never seals to the same bytes.
        assert_ne!(seal(&key, &doc(FAKE)).unwrap(), sealed);
        // Another hash does not open it.
        assert!(private
            .decrypt(Oaep::new::<sha2::Sha512>(), &bytes)
            .is_err());
    }

    #[test]
    fn only_an_rsa_4096_key_is_a_sealing_key() {
        let small = RsaPrivateKey::new(&mut rand_core::OsRng, 2048).unwrap();
        let der = small.to_public_key().to_public_key_der().unwrap();
        let config = profiles::SealingConfig {
            key_ref: "local:small".into(),
            public_key: base64::engine::general_purpose::STANDARD.encode(der.as_bytes()),
        };
        assert_eq!(
            sealing_key(&config).err().unwrap().code,
            "sealing_key_invalid"
        );
        let garbage = profiles::SealingConfig {
            key_ref: "local:x".into(),
            public_key: "bm90IGEga2V5".into(),
        };
        assert!(sealing_key(&garbage).is_err());
        let (_, good) = pair();
        let mut spaced = good.clone();
        spaced.key_ref = "has space".into();
        assert!(sealing_key(&spaced).is_err());
    }

    #[test]
    fn errors_never_carry_the_key() {
        let (_, config) = pair();
        let key = sealing_key(config).unwrap();
        let too_long = format!("{FAKE}{}", "9".repeat(300));
        let bad_docs = [
            SealedDocument {
                owner_uid: 0,
                ..doc(FAKE)
            },
            SealedDocument {
                credential_id: "not-a-uuid",
                ..doc(FAKE)
            },
            doc(&too_long),
        ];
        for d in &bad_docs {
            let e = seal(&key, d).unwrap_err();
            let shown = serde_json::to_string(&e).unwrap() + &format!("{e:?}");
            assert!(!shown.contains(FAKE), "{shown}");
        }
        // Reading: a key with a space, two lines, no key, and a key over the
        // limit: no error quotes what was read.
        for input in [
            format!("{FAKE} trailing"),
            format!("{FAKE}\n{FAKE}\n"),
            String::new(),
            format!("{FAKE}{}", "x".repeat(300)),
        ] {
            let e = read_key(&mut input.as_bytes(), false).unwrap_err();
            let shown = serde_json::to_string(&e).unwrap() + &format!("{e:?}");
            assert!(!shown.contains(FAKE), "{shown}");
            assert_eq!(e.exit, 2);
        }
        assert!(format!("{:?}", doc(FAKE)).contains(r#"secret: "..""#));
    }

    #[test]
    fn read_key_takes_one_line() {
        for input in [FAKE.to_owned(), format!("{FAKE}\n"), format!("{FAKE}\r\n")] {
            assert_eq!(
                read_key(&mut input.as_bytes(), false).unwrap().as_str(),
                FAKE
            );
        }
        // A terminal read stops at the first newline.
        let typed = format!("{FAKE}\nleft for later");
        assert_eq!(
            read_key(&mut typed.as_bytes(), true).unwrap().as_str(),
            FAKE
        );
    }

    #[test]
    fn monthly_ceiling() {
        assert_eq!(ceiling_cents("20").unwrap(), 2000);
        assert_eq!(ceiling_cents("12.5").unwrap(), 1250);
        assert_eq!(ceiling_cents("0.01").unwrap(), 1);
        for bad in [
            "",
            "0",
            "0.00",
            "1.",
            ".5",
            "1.234",
            "-1",
            "1e3",
            "sk-fixture-x",
            "100000000",
        ] {
            // One fixed message for every refusal: nothing typed is repeated.
            let e = ceiling_cents(bad).unwrap_err();
            assert_eq!(e.message, ceiling_cents("").unwrap_err().message, "{bad}");
        }
    }

    #[test]
    fn human_text_shows_the_hint_and_never_more() {
        let row = json!({"credential_id":ID,"provider":"anthropic","hint":"wxyz","status":"active",
            "monthly_ceiling_cents":2050,"created_at":1_700_000_000_000_i64,"status_at":1_700_000_000_000_i64,
            "note":PROVIDER_ONLY_REVOCATION});
        let out = text("add", &row);
        assert!(
            out.contains("...wxyz") && out.contains("$20.50/month"),
            "{out}"
        );
        assert!(out.contains("2023-11-14T22:13:20Z"), "{out}");
        let list = text("list", &json!({"keys":[row.clone()]}));
        assert!(list.ends_with("1 key\n"), "{list}");
    }
}
