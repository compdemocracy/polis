//! The commands only a site administrator can use are not shown to anyone else.
//!
//! The site is asked once, after `polis auth login` and on `polis auth status`,
//! whether the account is a site administrator, and the answer is kept with the
//! sign-in, owner-only, per site. Every other command, help included, reads that
//! answer from the file and makes no request to decide what to show. Without it
//! these commands are not in the parser at all: help, schema, completion and
//! suggestions do not name them, and calling one fails as any unknown word does.
//!
//! This only decides what is advertised. The site checks every call itself.
use crate::profiles;
use polis_client::Client;
use polis_contracts::delphi_entitlements::{CallerResponse, CALLER_QUERY, PATH};
use serde_json::{json, Value};

/// Commands whose site route answers only accounts in the site's ADMIN_UIDS.
/// A command that a conversation's owner, a moderator or any other account can
/// also use does not belong here.
pub const COMMANDS: &[&str] = &[
    "conversation activity",
    "conversation started",
    "delphi access grant",
    "delphi access list",
    "delphi access revoke",
    "ops conversations list",
];
/// The question must not hold up a sign-in.
const ASK_SECONDS: u64 = 10;

/// The kept answer for the site these arguments select. No request, no prompt,
/// no Keychain, and nothing is created: anything missing or unreadable is no.
pub fn saved(args: &[String]) -> bool {
    let Ok(config) = profiles::Config::load(selected(args)) else {
        return false;
    };
    let site = config.default.clone();
    config
        .url(&site)
        .is_ok_and(|url| profiles::site_admin(&site, url))
}

/// `--site` as the parser will read it. The parser itself cannot be asked: what
/// it accepts depends on the answer.
fn selected(args: &[String]) -> Option<&str> {
    let mut rest = args.iter().skip(1).take_while(|a| *a != "--");
    while let Some(arg) = rest.next() {
        if arg == "--site" {
            return rest.next().map(String::as_str);
        }
        if let Some(site) = arg.strip_prefix("--site=") {
            return Some(site);
        }
    }
    None
}

/// Ask the site about the account now signed in, and keep the answer. True only
/// for a site administrator; a site that cannot be asked changes nothing and
/// never fails the command that asked.
fn refresh(config: &profiles::Config, site: &str, timeout: u64) -> bool {
    let ask = || {
        let url = config.url(site).ok()?;
        // The token the site has just accepted. Nothing is refreshed here.
        let token = profiles::token(site, url).ok()??;
        let ca = config.auth(site).ok()?.ca_file;
        let client = Client::with_ca(
            url,
            Some(token.clone()),
            timeout.min(ASK_SECONDS),
            ca.as_deref(),
        )
        .ok()?;
        let (key, value) = CALLER_QUERY;
        let answer = match client.request("GET", PATH, &[(key.into(), value.into())], None, false) {
            Ok(value) => serde_json::from_value::<CallerResponse>(value)
                .is_ok_and(|caller| caller.site_admin),
            // Refused, or a site without the question: not an administrator here.
            Err(e) if matches!(e.upstream["status"].as_u64(), Some(400..=428 | 430..=499)) => false,
            Err(_) => return Some(profiles::site_admin(site, url)),
        };
        profiles::store_site_admin(site, url, &token, answer).ok()?;
        Some(answer)
    };
    ask().unwrap_or(false)
}

/// Add to a sign-in's receipt what a site administrator can now use. Anyone
/// else's receipt is unchanged.
pub fn announce(mut receipt: Value, config: &profiles::Config, site: &str, timeout: u64) -> Value {
    if refresh(config, site, timeout) {
        receipt["site_administrator"] = json!(true);
        receipt["site_administrator_commands"] = json!(COMMANDS);
    }
    receipt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selected_site_is_read_as_the_parser_reads_it() {
        let pick = |args: &[&str]| {
            let all: Vec<String> = std::iter::once("polis")
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect();
            selected(&all).map(str::to_owned)
        };
        assert_eq!(pick(&["delphi", "--help"]), None);
        assert_eq!(pick(&["--site", "local", "help"]).as_deref(), Some("local"));
        assert_eq!(pick(&["help", "--site=local"]).as_deref(), Some("local"));
        assert_eq!(pick(&["help", "--site"]), None);
        assert_eq!(pick(&["comment", "id", "--", "--site=local"]), None);
    }
}
