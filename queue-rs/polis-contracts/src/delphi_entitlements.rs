//! The Polis 2 permission rows (table delphi_entitlements): list, give, remove.
//! Served by polis-api only, for site administrators (numeric ADMIN_UIDS),
//! when POLIS_API_DELPHI_ENTITLEMENT_WRITES=1 and RUST_API_ROUTES selects
//! delphiEntitlements. The row is what Node's isDelphiEntitled reads under
//! POLIS_DELPHI_ENTITLEMENT=db; this module never reads a token claim.
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/api/v3/delphi/entitlements";
pub const MAX_BODY_BYTES: usize = 1024;
pub const MAX_ROWS: usize = 10_000;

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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrantRequest {
    pub uid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevokeRequest {
    pub uid: i32,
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
    pub const METHOD: &str = "polis_err_delphi_entitlements_method";
    pub const READ: &str = "polis_err_delphi_entitlements_read";
    pub const WRITE: &str = "polis_err_delphi_entitlements_write";
    pub const BUSY: &str = "polis_err_delphi_entitlements_busy";
}
