//! Staged OIDC first use; no route calls this module.
//!
//! The caller verifies the token first, then provisions on EVERY authenticated
//! request (including reads), BEFORE route field validation. That ordering is a
//! caller contract, not a decision made here. Use a bounded primary connection;
//! no provider fetch, signing, or slow callback belongs in the transaction.
use crate::{
    Uid,
    observability::{Counters, Event},
};
use postgres::{Client, GenericClient, error::SqlState};
use serde_json::Value;

/// Mapped verified claims. No Debug: profile/credential values are not logs.
/// email_verified is never persisted. It decides one thing: a sign-in with no
/// mapping is given an existing account that has its email only when the
/// claim is exactly `true` (`email_confirmed`). No claim that grants a Polis
/// permission is mapped: whether an account may use Polis 2 is recorded by
/// Polis, not read from the token.
pub struct Profile {
    pub subject: String,
    pub email: String,
    pub display_name: String,
    pub username: String,
    /// The namespaced `<namespace>email_verified` claim when the token
    /// carries one, otherwise the standard `email_verified` claim.
    pub email_verified: Option<Value>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidUserData,
    Unavailable,
    /// An unacknowledged COMMIT is not proof of rollback. Never blindly retry.
    CommitUnknown,
    /// A sign-in with no mapping carries the email of an existing account and
    /// its token does not say the email is confirmed. Nothing was written.
    EmailUnconfirmed,
}

impl Profile {
    /// Only call with claims whose signature, issuer, audience and time have
    /// already been verified. Empty strings follow JavaScript's || fallbacks;
    /// whitespace is preserved. Malformed non-string profile fields refuse.
    pub fn from_verified_claims(claims: &Value, namespace: &str) -> Result<Self, Error> {
        fn string(v: Option<&Value>) -> Result<Option<&str>, Error> {
            match v {
                None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(None),
                Some(Value::Number(n)) if n.as_f64() == Some(0.0) => Ok(None),
                Some(Value::String(s)) => Ok((!s.is_empty()).then_some(s)),
                _ => Err(Error::InvalidUserData),
            }
        }
        let subject = string(claims.get("sub"))?.ok_or(Error::InvalidUserData)?;
        if subject.len() > 255 {
            return Err(Error::InvalidUserData);
        }
        let email = match string(claims.get("email"))? {
            Some(s) => s,
            None => {
                string(claims.get(format!("{namespace}email")))?.ok_or(Error::InvalidUserData)?
            }
        };
        let nickname = string(claims.get("nickname"))?;
        let name = match string(claims.get("name"))? {
            Some(s) => Some(s),
            None => string(claims.get(format!("{namespace}name")))?,
        };
        let local = email.split('@').next().unwrap_or("");
        Ok(Self {
            subject: subject.into(),
            email: email.into(),
            display_name: name.or(nickname).unwrap_or(local).into(),
            username: nickname.unwrap_or(local).into(),
            email_verified: claims
                .get(format!("{namespace}email_verified"))
                .or_else(|| claims.get("email_verified"))
                .cloned(),
        })
    }

    /// Whether the token says its email is confirmed: only the boolean
    /// `true`. A missing claim is treated as not confirmed, as is any other
    /// value (a string "true" among them).
    pub fn email_confirmed(&self) -> bool {
        matches!(self.email_verified, Some(Value::Bool(true)))
    }
}

/// One complete transaction per attempt, with the admission timeout policy.
/// Uniqueness losers roll back the account AND mapping before re-resolving on
/// primary (three attempts maximum); lock timeouts are never retried.
pub fn provision(
    client: &mut Client,
    profile: &Profile,
    counters: &Counters,
) -> Result<Uid, Error> {
    for attempt in 0..3 {
        let mut tx = crate::transaction::begin(client).map_err(|_| Error::Unavailable)?;
        match resolve(&mut PostgresStore(&mut tx), profile) {
            Ok(Resolved::Unconfirmed) => {
                // Nothing was written; end the transaction and refuse.
                tx.rollback().map_err(|_| Error::Unavailable)?;
                return Err(Error::EmailUnconfirmed);
            }
            Ok(Resolved::Account(uid, created)) => {
                tx.commit().map_err(|_| Error::CommitUnknown)?;
                if created {
                    counters.record(Event::UserCreatedOidc);
                }
                return Ok(uid);
            }
            Err(error) => {
                tx.rollback().map_err(|_| Error::Unavailable)?;
                if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
                    counters.record(Event::LockTimeout);
                }
                if error.code() == Some(&SqlState::UNIQUE_VIOLATION) && attempt < 2 {
                    counters.record(Event::UniqueViolationRetry);
                } else {
                    return Err(Error::Unavailable);
                }
            }
        }
    }
    Err(Error::Unavailable)
}

trait Store {
    type Error;
    fn mapping(&mut self, sub: &str) -> Result<Option<Uid>, Self::Error>;
    /// A new account for the email; None, with nothing written, when an
    /// account already has it.
    fn create_account(&mut self, p: &Profile) -> Result<Option<Uid>, Self::Error>;
    /// The account that has the email, and the subject it is mapped to.
    fn existing_account(&mut self, email: &str) -> Result<(Uid, Option<String>), Self::Error>;
    /// The account takes the sign-in's names.
    fn rename(&mut self, uid: Uid, p: &Profile) -> Result<(), Self::Error>;
    fn replace_mapping(&mut self, sub: &str, uid: Uid) -> Result<(), Self::Error>;
}
/// What a sign-in resolves to: an account (and whether it was created), or a
/// refusal with nothing written.
#[derive(Debug, PartialEq, Eq)]
enum Resolved {
    Account(Uid, bool),
    Unconfirmed,
}
fn resolve<S: Store>(store: &mut S, p: &Profile) -> Result<Resolved, S::Error> {
    if let Some(uid) = store.mapping(&p.subject)? {
        return Ok(Resolved::Account(uid, false));
    }
    if let Some(uid) = store.create_account(p)? {
        store.replace_mapping(&p.subject, uid)?;
        return Ok(Resolved::Account(uid, true));
    }
    // Read after the conflict, under READ COMMITTED: a concurrent first use
    // by this same subject is seen with its mapping.
    let (uid, mapped) = store.existing_account(&p.email)?;
    if mapped.as_deref() == Some(p.subject.as_str()) {
        return Ok(Resolved::Account(uid, false));
    }
    // An existing account goes to a new sign-in only with a confirmed email.
    if !p.email_confirmed() {
        return Ok(Resolved::Unconfirmed);
    }
    store.rename(uid, p)?;
    store.replace_mapping(&p.subject, uid)?;
    Ok(Resolved::Account(uid, false))
}
struct PostgresStore<'a, T>(&'a mut T);
impl<T: GenericClient> Store for PostgresStore<'_, T> {
    type Error = postgres::Error;
    fn mapping(&mut self, sub: &str) -> Result<Option<Uid>, Self::Error> {
        self.0
            .query_opt(
                "SELECT uid FROM oidc_user_mappings WHERE oidc_sub=$1",
                &[&sub],
            )?
            .map(|r| r.try_get(0).map(Uid))
            .transpose()
    }
    fn create_account(&mut self, p: &Profile) -> Result<Option<Uid>, Self::Error> {
        // The default site_id and site_owner are intentionally omitted.
        self.0
            .query_opt(
                "INSERT INTO users(email,hname,username,is_owner,created)
          VALUES($1,$2,$3,true,now_as_millis())
          ON CONFLICT(email) DO NOTHING
          RETURNING uid",
                &[&p.email, &p.display_name, &p.username],
            )?
            .map(|r| r.try_get(0).map(Uid))
            .transpose()
    }
    fn existing_account(&mut self, email: &str) -> Result<(Uid, Option<String>), Self::Error> {
        let r = self.0.query_one(
            "SELECT u.uid, m.oidc_sub FROM users u
             LEFT JOIN oidc_user_mappings m ON m.uid = u.uid WHERE u.email=$1",
            &[&email],
        )?;
        Ok((Uid(r.try_get(0)?), r.try_get(1)?))
    }
    fn rename(&mut self, uid: Uid, p: &Profile) -> Result<(), Self::Error> {
        // Only names change: existing owner rights and site stay intact.
        self.0.execute(
            "UPDATE users SET hname=$2,username=$3 WHERE uid=$1",
            &[&uid.0, &p.display_name, &p.username],
        )?;
        Ok(())
    }
    fn replace_mapping(&mut self, sub: &str, uid: Uid) -> Result<(), Self::Error> {
        // The account's INSERT or rename holds its row lock through COMMIT. A
        // new sign-in whose email is confirmed takes this account. Never
        // delete a concurrent winner for this sub at another uid: the INSERT
        // must conflict and roll back our user.
        if let Some(row) = self.0.query_opt(
            "SELECT oidc_sub FROM oidc_user_mappings WHERE uid=$1",
            &[&uid.0],
        )? && row.try_get::<_, String>(0)? == sub
        {
            return Ok(());
        }
        self.0
            .execute("DELETE FROM oidc_user_mappings WHERE uid=$1", &[&uid.0])?;
        self.0.execute(
            "INSERT INTO oidc_user_mappings(oidc_sub,uid,created) VALUES($1,$2,now_as_millis())",
            &[&sub, &uid.0],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    /// The claim the identity provider uses to say an account may use Polis 2,
    /// spelled in two pieces so this file does not contain it whole.
    const POLIS_2_CLAIM: &str = concat!("delphi", "_enabled");

    /// Whether an account may use Polis 2 is Polis's to record, not a token
    /// claim: no source file of this crate, and none of the API crate that
    /// verifies tokens and serves routes, reads it.
    #[test]
    fn no_source_reads_the_polis_2_claim() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut read = vec![];
        for dir in [crates.join("src"), crates.join("../polis-api/src")] {
            let mut stack = vec![dir];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().is_some_and(|e| e == "rs")
                        && std::fs::read_to_string(&path)
                            .unwrap()
                            .contains(POLIS_2_CLAIM)
                    {
                        read.push(path);
                    }
                }
            }
        }
        assert!(read.is_empty(), "{read:?}");
    }

    #[test]
    fn every_claim_fallback_and_metadata() {
        for (claims, email, display, username) in [
            (
                json!({"email":"e@x","ns/email":"ignored","name":"Name","ns/name":"ignored","nickname":"Nick"}),
                "e@x",
                "Name",
                "Nick",
            ),
            (
                json!({"email":"","ns/email":"e@x","name":"","ns/name":"Namespaced","nickname":"Nick"}),
                "e@x",
                "Namespaced",
                "Nick",
            ),
            (
                json!({"ns/email":"e@x","nickname":"Nick"}),
                "e@x",
                "Nick",
                "Nick",
            ),
            (
                json!({"email":"local@x","name":null,"nickname":""}),
                "local@x",
                "local",
                "local",
            ),
            (json!({"email":"no-at"}), "no-at", "no-at", "no-at"),
            (json!({"email":"@x"}), "@x", "", ""),
            (
                json!({"email":" ","name":" ","nickname":" "}),
                " ",
                " ",
                " ",
            ),
            (
                json!({"email":false,"ns/email":"e@x","name":0,"ns/name":"N"}),
                "e@x",
                "N",
                "e",
            ),
        ] {
            let mut claims = claims;
            claims["sub"] = json!("subject");
            claims["email_verified"] = json!(false);
            // The Polis 2 permission claim may be present; it is not read.
            claims[format!("ns/{POLIS_2_CLAIM}")] = json!(true);
            let p = Profile::from_verified_claims(&claims, "ns/").unwrap();
            assert_eq!(
                (&*p.email, &*p.display_name, &*p.username),
                (email, display, username)
            );
            assert_eq!(p.email_verified, Some(json!(false)));
        }
        for c in [
            json!({"sub":"s"}),
            json!({"email":"e"}),
            json!({"sub":"s","email":true}),
            json!({"sub":"s","email":"e","nickname":[]}),
        ] {
            assert!(matches!(
                Profile::from_verified_claims(&c, "ns/"),
                Err(Error::InvalidUserData)
            ));
        }
    }
    struct Fake {
        hit: Option<Uid>,
        /// The account that has the email (None: no account has it) and the
        /// subject it is mapped to.
        existing: Option<(Uid, Option<&'static str>)>,
        calls: Vec<&'static str>,
    }
    impl Store for Fake {
        type Error = ();
        fn mapping(&mut self, _: &str) -> Result<Option<Uid>, ()> {
            self.calls.push("lookup");
            Ok(self.hit)
        }
        fn create_account(&mut self, _: &Profile) -> Result<Option<Uid>, ()> {
            self.calls.push("create");
            Ok(self.existing.is_none().then_some(Uid(8)))
        }
        fn existing_account(&mut self, _: &str) -> Result<(Uid, Option<String>), ()> {
            self.calls.push("existing");
            let (uid, sub) = self.existing.unwrap();
            Ok((uid, sub.map(str::to_owned)))
        }
        fn rename(&mut self, uid: Uid, _: &Profile) -> Result<(), ()> {
            assert_eq!(uid, Uid(7));
            self.calls.push("rename");
            Ok(())
        }
        fn replace_mapping(&mut self, _: &str, _: Uid) -> Result<(), ()> {
            self.calls.push("replace mapping");
            Ok(())
        }
    }
    fn profile(claims: Value) -> Profile {
        let mut claims = claims;
        claims["sub"] = json!("s");
        claims["email"] = json!("e");
        Profile::from_verified_claims(&claims, "ns/").unwrap()
    }
    #[test]
    fn confirmed_claim_namespaced_first_and_only_true() {
        for (claims, confirmed) in [
            (json!({}), false),
            (json!({"email_verified": true}), true),
            (json!({"ns/email_verified": true}), true),
            (json!({"email_verified": false}), false),
            (
                json!({"ns/email_verified": false, "email_verified": true}),
                false,
            ),
            (
                json!({"ns/email_verified": null, "email_verified": true}),
                false,
            ),
            (json!({"email_verified": "true"}), false),
            (json!({"email_verified": 1}), false),
        ] {
            assert_eq!(
                profile(claims.clone()).email_confirmed(),
                confirmed,
                "{claims}"
            );
        }
    }
    #[test]
    fn hit_does_not_update_profile_and_only_a_confirmed_email_takes_an_account() {
        let unconfirmed = profile(json!({}));
        let confirmed = profile(json!({"ns/email_verified": true}));
        for (p, hit, existing, expected, calls) in [
            // A mapped subject: one read, whatever its claims say.
            (
                &unconfirmed,
                Some(Uid(7)),
                Some((Uid(7), Some("s"))),
                Resolved::Account(Uid(7), false),
                vec!["lookup"],
            ),
            // No account has the email: a new account, confirmed or not.
            (
                &unconfirmed,
                None,
                None,
                Resolved::Account(Uid(8), true),
                vec!["lookup", "create", "replace mapping"],
            ),
            // Another subject's account, unconfirmed: refused, nothing written.
            (
                &unconfirmed,
                None,
                Some((Uid(7), Some("other"))),
                Resolved::Unconfirmed,
                vec!["lookup", "create", "existing"],
            ),
            // An account with no mapping, unconfirmed: refused too.
            (
                &unconfirmed,
                None,
                Some((Uid(7), None)),
                Resolved::Unconfirmed,
                vec!["lookup", "create", "existing"],
            ),
            // This subject's own account, seen after a concurrent first use.
            (
                &unconfirmed,
                None,
                Some((Uid(7), Some("s"))),
                Resolved::Account(Uid(7), false),
                vec!["lookup", "create", "existing"],
            ),
            // Confirmed: names and mapping move, as before.
            (
                &confirmed,
                None,
                Some((Uid(7), Some("other"))),
                Resolved::Account(Uid(7), false),
                vec!["lookup", "create", "existing", "rename", "replace mapping"],
            ),
        ] {
            let mut f = Fake {
                hit,
                existing,
                calls: vec![],
            };
            assert_eq!(resolve(&mut f, p), Ok(expected));
            assert_eq!(f.calls, calls);
        }
    }
}
