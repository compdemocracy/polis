//! The Polis 2 permission rows (table delphi_entitlements): list, give, remove;
//! and whether the caller is a site administrator.
//! Served by polis-api only, for site administrators (numeric ADMIN_UIDS),
//! when POLIS_API_DELPHI_ENTITLEMENT_WRITES=1 and RUST_API_ROUTES selects
//! delphiEntitlements. The row is what Node's isDelphiEntitled reads under
//! POLIS_DELPHI_ENTITLEMENT=db; this module never reads a token claim.
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/api/v3/delphi/entitlements";
pub const MAX_BODY_BYTES: usize = 1024;
pub const MAX_ROWS: usize = 10_000;
/// `GET PATH?caller=me`: whether the signed-in caller is a site administrator,
/// as `CallerResponse`. It names nobody else and reads no permission row.
pub const CALLER_QUERY: (&str, &str) = ("caller", "me");
/// users.email is varchar(256).
pub const MAX_EMAIL_CHARS: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum Source {
    #[serde(rename = "site_admin")]
    SiteAdmin,
    #[serde(rename = "auth0_role")]
    Auth0Role,
}
impl Source {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SiteAdmin => "site_admin",
            Self::Auth0Role => "auth0_role",
        }
    }
}

/// The account a give or removal names: exactly one of `uid` and `email`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Account {
    Uid(i32),
    Email(String),
}
impl Account {
    /// None unless exactly one is present and well formed.
    pub fn from_parts(uid: Option<i32>, email: Option<String>) -> Option<Self> {
        match (uid, email) {
            (Some(uid), None) if uid >= 1 => Some(Self::Uid(uid)),
            (None, Some(email)) if valid_email(&email) => Some(Self::Email(email)),
            _ => None,
        }
    }
    pub fn into_parts(self) -> (Option<i32>, Option<String>) {
        match self {
            Self::Uid(uid) => (Some(uid), None),
            Self::Email(email) => (None, Some(email)),
        }
    }
}

/// Enough of a shape to tell an email from a uid or a slip. Whether an account
/// has it is the database's answer.
pub fn valid_email(raw: &str) -> bool {
    raw.chars().count() <= MAX_EMAIL_CHARS
        && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
        && raw.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
}

/// A field that may be left out but is never null.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrantRequest {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub uid: Option<i32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevokeRequest {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub uid: Option<i32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub email: Option<String>,
}

/// The answer to `GET PATH?caller=me`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CallerResponse {
    pub site_admin: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub uid: i32,
    /// Milliseconds since the epoch, as every Polis timestamp.
    pub granted_at: i64,
    pub granted_by: Option<i32>,
    pub source: Source,
    /// users.email for the account, or null. See question 3: if Colin rules
    /// no, the handler sends null here and the field stays.
    pub email: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ListResponse {
    pub rows: Vec<Row>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChangeResponse {
    pub uid: i32,
    pub changed: bool,
    /// POST: the row now held. DELETE: the row removed, or null if none.
    pub row: Option<Row>,
}

pub mod code {
    pub const BAD_REQUEST: &str = "polis_err_delphi_entitlements_bad_request";
    pub const AUTH_REQUIRED: &str = "polis_err_delphi_entitlements_auth_required";
    pub const NOT_SITE_ADMIN: &str = "polis_err_delphi_entitlements_not_site_admin";
    pub const NO_ACCOUNT: &str = "polis_err_delphi_entitlements_no_account";
    pub const NO_ACCOUNT_EMAIL: &str = "polis_err_delphi_entitlements_no_account_email";
    pub const EMAIL_AMBIGUOUS: &str = "polis_err_delphi_entitlements_email_ambiguous";
    pub const METHOD: &str = "polis_err_delphi_entitlements_method";
    pub const READ: &str = "polis_err_delphi_entitlements_read";
    pub const WRITE: &str = "polis_err_delphi_entitlements_write";
    pub const BUSY: &str = "polis_err_delphi_entitlements_busy";
}
