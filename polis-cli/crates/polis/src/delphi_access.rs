//! `polis delphi access list | grant <EMAIL|UID> | revoke <EMAIL|UID>`: list, give
//! and remove the Polis 2 permission (one row per account) through the selected
//! site's typed route. The site finds the account an email belongs to. These
//! commands exist only for a site administrator (site_admin.rs). Every number and sentence
//! printed comes from the site's answer; a missing field is an incomplete
//! answer, never filled in. No token is ever printed.
use crate::{client, profiles};
use clap::ArgMatches;
use polis_contracts::{
    delphi_entitlements::{
        code, valid_email, Account, ChangeResponse, GrantRequest, ListResponse, RevokeRequest, Row,
        Source, MAX_ROWS, PATH,
    },
    Error, Result,
};
use serde_json::Value;

const RERUN: &str = "Re-run the same command; giving and removing are safe to repeat.";

fn route_off() -> Error {
    let mut e = Error::new(
        "capability_unavailable",
        "The Polis 2 permission route is not enabled on this site.",
        "Ask the site operator; nothing was changed.",
        8,
    );
    e.outcome = "rejected";
    e
}

fn incomplete() -> Error {
    let mut e = Error::new(
        "invalid_response",
        "The site returned an incomplete answer about the Polis 2 permission.",
        "Run polis delphi access list to read the current rows; nothing was assumed.",
        1,
    );
    e.outcome = "rejected";
    e
}

/// An account number: a decimal from 1 to 2147483647, checked before any
/// credential is read or request sent.
pub(crate) fn parse_uid(raw: &str) -> Result<i32> {
    let refused = || Error::input("Use an account number (uid): a decimal from 1 to 2147483647.");
    if raw.is_empty()
        || raw.len() > 10
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || raw.starts_with('0')
    {
        return Err(refused());
    }
    raw.parse::<i32>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(refused)
}

/// An email when there is an @ in it, otherwise an account number.
fn parse_account(raw: &str) -> Result<Account> {
    if !raw.contains('@') {
        return parse_uid(raw)
            .map(Account::Uid)
            .map_err(|_| Error::input("Use the account's email, or its account number (uid): a decimal from 1 to 2147483647."));
    }
    if !valid_email(raw) {
        return Err(Error::input("That is not an email address."));
    }
    Ok(Account::Email(raw.to_owned()))
}

/// Whether an answer is about the account that was asked for. For an email the
/// site chose the account, so the row must carry that email.
fn answers(account: &Account, change: &ChangeResponse) -> bool {
    match account {
        Account::Uid(uid) => change.uid == *uid,
        Account::Email(email) => {
            change.uid >= 1
                && change.row.as_ref().is_none_or(|row| {
                    row.email
                        .as_ref()
                        .is_some_and(|held| held.to_lowercase() == email.to_lowercase())
                })
        }
    }
}

fn source(m: &ArgMatches) -> Option<Source> {
    match m.get_one::<String>("source").map(String::as_str) {
        Some("site_admin") => Some(Source::SiteAdmin),
        Some("auth0_role") => Some(Source::Auth0Role),
        _ => None,
    }
}

/// Map the site's refusal onto the CLI's exit codes. The site's own code and a
/// plain sentence are kept from the shared guidance; only the exit, the
/// outcome and, for an uncertain write, the action are set here.
fn refine(mut e: Error, write: bool) -> Error {
    let status = e.upstream.get("status").and_then(Value::as_u64);
    let upstream = e
        .upstream
        .get("code")
        .and_then(Value::as_str)
        .filter(|c| c.starts_with("polis_err_delphi_entitlements_"))
        .map(str::to_owned);
    match status {
        // Node answers a path it has no route for: the route is off here.
        Some(404) if upstream.is_none() => return route_off(),
        Some(401) => {
            e.exit = 3;
            e.outcome = "rejected";
        }
        Some(400..=499) if status != Some(429) => {
            e.exit = 4;
            e.outcome = "rejected";
        }
        Some(500..=599) => {
            let read_failed = upstream.as_deref() == Some(code::READ);
            if write && !read_failed {
                e.exit = 7;
                e.outcome = "unknown";
                e.action = RERUN;
            } else {
                // A failed read changed nothing.
                e.exit = 1;
                e.outcome = "rejected";
            }
        }
        _ => {
            // No answer, or an answer that could not be read, after a write
            // was sent.
            if write && e.exit == 7 {
                e.action = RERUN;
            }
        }
    }
    e
}

fn valid_row(row: &Row) -> bool {
    row.uid >= 1 && row.granted_by.is_none_or(|by| by >= 1)
}

pub fn execute(
    path: &str,
    m: &ArgMatches,
    config: &profiles::Config,
    site: &str,
    timeout: u64,
) -> Result<Value> {
    match path {
        "delphi access list" => {
            let c = client(config, site, timeout, true)?;
            let value = c
                .request("GET", PATH, &[], None, false)
                .map_err(|e| refine(e, false))?;
            let list: ListResponse = serde_json::from_value(value).map_err(|_| incomplete())?;
            if list.rows.len() > MAX_ROWS || !list.rows.iter().all(valid_row) {
                return Err(incomplete());
            }
            serde_json::to_value(&list).map_err(|_| incomplete())
        }
        "delphi access grant" | "delphi access revoke" => {
            let grant = path == "delphi access grant";
            let account = parse_account(
                m.get_one::<String>("account")
                    .map(String::as_str)
                    .unwrap_or(""),
            )?;
            let (uid, email) = account.clone().into_parts();
            let encoded = if grant {
                serde_json::to_value(GrantRequest {
                    uid,
                    email,
                    source: source(m),
                })
            } else {
                serde_json::to_value(RevokeRequest { uid, email })
            };
            let body = encoded.map_err(|_| Error::input("Cannot encode the request."))?;
            let c = client(config, site, timeout, true)?;
            let value = c
                .request(
                    if grant { "POST" } else { "DELETE" },
                    PATH,
                    &[],
                    Some(body),
                    true,
                )
                .map_err(|e| refine(e, true))?;
            let change: ChangeResponse = serde_json::from_value(value).map_err(|_| incomplete())?;
            let row_ok = change
                .row
                .as_ref()
                .is_none_or(|r| r.uid == change.uid && valid_row(r));
            let shape_ok = if grant {
                change.row.is_some()
            } else {
                change.changed == change.row.is_some()
            };
            if !answers(&account, &change) || !row_ok || !shape_ok {
                return Err(incomplete());
            }
            serde_json::to_value(&change).map_err(|_| incomplete())
        }
        _ => unreachable!(),
    }
}

/// Milliseconds since the epoch as UTC ISO-8601, to the second.
pub(crate) fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        sod % 3600 / 60,
        sod % 60
    )
}

/// Human output; `action` is list, grant or revoke. The value is the typed
/// response this module returned, so its shape is already checked.
pub fn text(action: &str, value: &Value) -> String {
    if action == "list" {
        let Ok(list) = serde_json::from_value::<ListResponse>(value.clone()) else {
            return String::new();
        };
        let mut rows = vec![[
            "uid".to_owned(),
            "granted (UTC)".to_owned(),
            "by".to_owned(),
            "source".to_owned(),
            "email".to_owned(),
        ]];
        for r in &list.rows {
            rows.push([
                r.uid.to_string(),
                iso_utc(r.granted_at),
                r.granted_by.map_or("-".to_owned(), |b| b.to_string()),
                r.source.as_str().to_owned(),
                r.email.clone().unwrap_or_else(|| "-".to_owned()),
            ]);
        }
        let mut widths = [0usize; 5];
        for row in &rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count());
            }
        }
        let mut out = String::new();
        for row in &rows {
            let line = row
                .iter()
                .zip(widths)
                .map(|(cell, w)| format!("{cell:<w$}"))
                .collect::<Vec<_>>()
                .join("  ");
            out.push_str(line.trim_end());
            out.push('\n');
        }
        let n = list.rows.len();
        out.push_str(&format!("{n} account{}", if n == 1 { "" } else { "s" }));
        if list.truncated {
            out.push_str(&format!(" (first {MAX_ROWS} shown)"));
        }
        out.push('\n');
        return out;
    }
    let Ok(change) = serde_json::from_value::<ChangeResponse>(value.clone()) else {
        return String::new();
    };
    // The email beside the number, so a give by either one shows whose it is.
    let uid = match change.row.as_ref().and_then(|r| r.email.as_deref()) {
        Some(email) => format!("{} ({email})", change.uid),
        None => change.uid.to_string(),
    };
    let line = match (action, change.changed) {
        ("grant", true) => format!("Account {uid} now has the Polis 2 permission."),
        ("grant", false) => format!(
            "Account {uid} already had the Polis 2 permission (source {}); nothing changed.",
            change.row.as_ref().map_or("unknown", |r| r.source.as_str())
        ),
        (_, true) => format!("Account {uid} no longer has the Polis 2 permission."),
        (_, false) => {
            format!("Account {uid} did not have the Polis 2 permission; nothing changed.")
        }
    };
    line + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_numbers_are_strict_decimals() {
        for ok in ["1", "42", "2147483647"] {
            assert!(parse_uid(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "0",
            "-1",
            "+1",
            "01",
            " 1",
            "1.0",
            "2147483648",
            "99999999999",
            "1e3",
            "abc",
        ] {
            let e = parse_uid(bad).unwrap_err();
            assert_eq!(e.exit, 2, "{bad}");
        }
    }
    #[test]
    fn an_at_sign_makes_it_an_email() {
        assert_eq!(
            parse_account("person@example.test").unwrap(),
            Account::Email("person@example.test".into())
        );
        assert_eq!(parse_account("1234").unwrap(), Account::Uid(1234));
        for bad in [
            "person",
            "@",
            "a@",
            "@b",
            "a@b@c",
            "a b@example.test",
            "0",
            "",
        ] {
            assert_eq!(parse_account(bad).unwrap_err().exit, 2, "{bad}");
        }
    }
    #[test]
    fn timestamps_print_as_utc() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(1_700_000_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(iso_utc(951_782_400_999), "2000-02-29T00:00:00Z");
    }
}
