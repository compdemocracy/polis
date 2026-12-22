//! Existing, conversation-scoped participant votes. Handoff is possible only
//! before the append is dispatched. Every subsequent failure is terminal.
use crate::post_votes_contract::{self as contract, ParsedFields};
use crate::routing_weights::replies::{self, Draw, PostPlan};
use crate::{
    comments, config, db,
    http::{Outgoing, Request},
    js::{self, Js},
    next_comment,
    route::{self, App, Res},
};
use anyhow::{Context, Result};
use contract::{AcceptedVote, DurableSuccess, FollowOn, FollowOnState, NotificationState};
use polis_auth::{PostgresLookup, Uid, Zid, admission as join, participant, xid_account};
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::CachedPlan;
use postgres::Client;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[path = "post_votes_classify.rs"]
pub(crate) mod classify;

#[path = "writer_priorities.rs"]
mod writer_priorities;

#[path = "writer_wait.rs"]
pub(crate) mod wait;

#[path = "post_votes_observe.rs"]
pub(crate) mod observe;
pub(crate) use observe::Observer;

#[path = "post_votes_write_check.rs"]
pub(crate) mod write_check;

#[path = "post_votes_identity.rs"]
pub(crate) mod identity;

pub const PATH: &str = contract::PATH;
// The comment contract is compiled into this crate by path. It names these
// four parsers by their path in the contracts crate, which here is this
// module's path.
pub(crate) use contract::{InvalidField, boolean, integer, string};
pub(crate) const MAX_BODY_BYTES: usize = 65536;
const REJECTED_COMMENT_MOD: i32 = -1;
pub(crate) const ADMISSION_DEADLINE: Duration = Duration::from_millis(250);
pub(crate) const DISPATCH_DEADLINE: Duration = Duration::from_secs(1);
// Accepted work may outlive the HTTP response. Report writer contention while
// preserving queue position until the pool's dispatched-acquisition cutoff.
const DISPATCH_ACQUIRE_ALARM: Duration = Duration::from_secs(1);

pub(crate) struct Writer {
    slots: Arc<VoteSlots>,
    pool: Arc<db::Pool>,
    background: Arc<NotificationPool>,
    verifier: participant::Verifier,
    reads: Arc<db::Pool>,
    admins: Vec<i32>,
    priorities: Arc<writer_priorities::Cache>,
    follow_on: Arc<FollowOnLane>,
    /// `POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1`: the identity cases that
    /// write nothing (`IDENTITY_NO_WRITE_SWITCH`). Off, admission is exactly
    /// what it was before the switch existed.
    pub(crate) identity_no_write: bool,
    /// With the identity switch: the pool every admission that is not an
    /// ordinary member token's reads on (`identity_read_limits`). An external
    /// id's token, no token, a first contact and an account's token for
    /// another conversation never take or keep a members' admission slot.
    /// None with the switch off.
    pub(crate) identity_reads: Option<Arc<db::Pool>>,
    /// `POLIS_API_POST_VOTES_FIRST_CONTACT=1`: a first vote with no token and
    /// no external id (`FIRST_CONTACT_SWITCH`). None, the request is handed
    /// back exactly as before the switch existed.
    pub(crate) first_contact: Option<FirstContact>,
    /// `POLIS_API_POST_VOTES_WAIT=1` (`WAIT_SWITCH`): admission waits for its
    /// connection and the reply waits for the vote, within `wait`'s bounds,
    /// instead of handing the request back at 100 ms, 250 ms and 1 s. Off,
    /// every bound is what it was before the switch existed.
    pub(crate) wait: bool,
    /// `POLIS_API_POST_VOTES_CONVERSATIONS` (`Conversations`): the
    /// conversations whose votes this writer writes. The list limits writes,
    /// not the route: the route's revocation check (`route::serve`) runs
    /// first, so a revoked session gets its 401 for any conversation. Every
    /// other vote it does not list is handed back before this writer verifies
    /// its token or membership or takes any connection (`prepare`).
    pub(crate) conversations: Conversations,
    /// Effective topic-selection check: true for any valid `TOPICAL_COMMENT_RATIO`
    /// other than literal `"0"`, so votes with a saved topic agenda row are handed
    /// back to Node during admission. Literal `"0"` skips the SQL entirely.
    pub(crate) hand_back_topic_selections: bool,
}

/// What a first contact writes with: a pool of its own on the primary, and the
/// participant signing key. Nothing else uses this pool. A first vote takes
/// no connection of the vote append pool: its person, its vote and its star
/// are written here. A COMMIT whose acknowledgement was lost is asked about
/// on `looks`, a second pool of its own.
#[derive(Clone)]
pub(crate) struct FirstContact {
    pub(crate) pool: Arc<db::Pool>,
    /// The second look's reads (`commit_look_limits`), and nothing else's:
    /// a look that keeps asking never holds, or waits in the queue of, a
    /// connection that admits a vote or a comment.
    pub(crate) looks: Arc<db::Pool>,
    pub(crate) keys: Arc<polis_auth::keys::Keys>,
    pub(crate) issuer: String,
    pub(crate) audience: String,
}

/// The first contact's pool: two connections, 100 ms to get one, one second a
/// statement. The transaction's own bounds are `FIRST_CONTACT_BOUNDS`.
pub(crate) fn first_contact_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_millis(1000),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The identity reads' pool: two connections, 50 ms to get one, 100 ms a
/// statement. Full, it sheds: the request is handed back before dispatch,
/// inside the one admission deadline (`ADMISSION_DEADLINE`).
pub(crate) fn identity_read_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The second look's pool: two read connections on the primary, 50 ms to get
/// one, 100 ms a read. Only the look at a COMMIT whose acknowledgement was
/// lost reads here, so however long a look keeps asking, no admission waits
/// behind it (the identity reads' pool admits first votes; the comment
/// writer's read pool admits every comment). Two, so that two lost
/// acknowledgements at once each have one; a third look that finds both
/// taken counts it a failed read and asks again. No connection is opened
/// until a look asks.
pub(crate) fn commit_look_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The vote append pool: four connections, one second a statement. A
/// dispatched vote waits for a connection up to the pool's dispatched
/// acquisition cutoff (`db::ConnectionBounds`). The stop's drain bound is
/// sized from these (`shutdown::DRAIN_BOUND`).
pub(crate) fn writer_limits() -> db::Limits {
    db::Limits {
        size: 4,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_millis(1000),
        max_lifetime: Duration::from_secs(300),
    }
}

/// Each attempt's transaction, the person's statements and the vote's
/// together: 100 ms for a lock (the participant-number lock among them), one
/// second a statement and between statements, two seconds in all.
pub(crate) const FIRST_CONTACT_BOUNDS: join::Bounds = join::Bounds {
    statement: Duration::from_millis(1000),
    lock: Duration::from_millis(100),
    idle: Duration::from_millis(1000),
    transaction: Duration::from_millis(2000),
};

impl Writer {
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn startup_pools(&self) -> [&Arc<db::Pool>; 3] {
        // No rest pattern: new fields must be classified for this inventory.
        let Self {
            slots: _,
            pool,
            background,
            verifier: _,
            reads,
            admins: _,
            priorities: _,
            follow_on: _,
            identity_no_write: _,
            // Built only with the identity switch, which these inventories
            // never set; its own tests count it.
            identity_reads: _,
            first_contact: _,
            wait: _,
            conversations: _,
            hand_back_topic_selections: _,
        } = self;
        let NotificationPool {
            pool: background_pool,
            admitted: _,
            dropped: _,
            extended_info_dropped: _,
        } = background.as_ref();
        [pool, background_pool, reads]
    }

    pub(crate) fn set_revocations(&mut self, snapshot: Arc<polis_auth::revocation::Revocations>) {
        self.verifier.set_revocations(snapshot);
    }
    pub(crate) fn check_revocation(&self, raw: &str, now: u64) -> Result<(), polis_auth::Refusal> {
        self.verifier.check_revocation(raw, now)
    }

    /// The live writer `configure` builds in the main role, for the tests of
    /// its startup conditions.
    #[cfg(test)]
    pub(crate) fn from_env() -> Result<Option<Self>> {
        match configure(
            crate::shadow::Role::Main,
            polis_auth::keys::Keys::from_env_optional()?.as_ref(),
        )? {
            Configured::Live(writer) => Ok(Some(writer)),
            Configured::Off => Ok(None),
            Configured::Observe(_) => {
                anyhow::bail!("observe mode is built only by the shadow role")
            }
        }
    }

    fn admission(&self) -> Admission<'_> {
        Admission {
            verifier: &self.verifier,
            reads: &self.reads,
            admins: &self.admins,
            priorities: &self.priorities,
            follow_on: &self.follow_on,
            identity: self.identity_no_write,
            identity_reads: self.identity_reads.as_ref(),
            first_contact: self.first_contact.is_some(),
            conversations: Some(&self.conversations),
            check_topic_selections: self.hand_back_topic_selections,
            deadline: if self.wait {
                wait::ADMISSION
            } else {
                ADMISSION_DEADLINE
            },
        }
    }
}

/// What `POLIS_API_POST_VOTES` asks for. Unset, empty or `0` is off, as any
/// value but `1` was before observe existed; another value is a startup error
/// rather than a silent off.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Switch {
    Off,
    Live,
    Observe,
}

/// Whether live votes with a saved topic agenda must be handed back to Node.
/// Accepts explicit finite ratios in `[0, 1]`; absent, empty or
/// malformed values refuse startup so a missing setting never disables the
/// check. Only literal `"0"` skips the SQL check.
pub(crate) fn topical_selection_handback(raw: Option<&str>) -> Result<bool> {
    let raw = raw.filter(|value| !value.is_empty()).ok_or_else(|| {
        anyhow::anyhow!("post votes requires explicit TOPICAL_COMMENT_RATIO in [0, 1]")
    })?;
    if raw == "0" {
        return Ok(false);
    }
    // Unlike parseFloat, require the entire trimmed decimal to parse.
    let valid = raw
        .trim_matches(|c| matches!(c, ' ' | '\t'..='\r'))
        .parse::<f64>()
        .is_ok_and(|v| v.is_finite() && (0.0..=1.0).contains(&v));
    anyhow::ensure!(
        valid,
        "post votes requires TOPICAL_COMMENT_RATIO to be a finite number in [0, 1]"
    );
    Ok(true)
}

fn switch() -> Result<Switch> {
    match std::env::var("POLIS_API_POST_VOTES").ok().as_deref() {
        None | Some("" | "0") => Ok(Switch::Off),
        Some("1") => Ok(Switch::Live),
        Some("observe") => Ok(Switch::Observe),
        Some(_) => anyhow::bail!("POLIS_API_POST_VOTES must be unset, 0, 1 or observe"),
    }
}

/// The identity switch of the live writer. Unset, empty or `0` is off: every
/// request is admitted, refused and handed back exactly as before the switch
/// existed. `1` also serves, with no row written and no token minted, an
/// external-id token's member, a member token beside the four external-id
/// keys, a member of a conversation that requires or lists external ids, and
/// a Treevite member whose row is the token's; and it answers, with Node's
/// bytes, the refusals Node's participant middleware makes before writing.
/// Read only by the main role, and accepted only beside
/// `POLIS_API_POST_VOTES=1`; another value is a startup error.
pub(crate) const IDENTITY_NO_WRITE_SWITCH: &str = "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE";

fn identity_no_write_switch() -> Result<bool> {
    match std::env::var(IDENTITY_NO_WRITE_SWITCH).ok().as_deref() {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("{IDENTITY_NO_WRITE_SWITCH} must be unset, 0 or 1"),
    }
}

/// The first-contact switch of the live writer. Unset, empty or `0` is off:
/// a vote with no token and no external id is handed back, as before the
/// switch existed. `1` serves it: the conversation's open check and the
/// fields first, with nothing written; then a user and a participant on a pool
/// of the first contact's own, the vote, and an anonymous participant token in
/// the reply. With it, a member token whose participant row is gone gets a
/// new participant for its user and a new token (`rejoin_turn`), and the vote
/// is never stored under the number the token carries; a token for another
/// conversation into a closed conversation is refused first, with nothing
/// written and no token. Read only by the main role, and accepted only beside
/// `POLIS_API_POST_VOTES=1` and `POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1`;
/// the participant signing key is then required. Another value is a startup
/// error.
pub(crate) const FIRST_CONTACT_SWITCH: &str = "POLIS_API_POST_VOTES_FIRST_CONTACT";

/// The live writer's wait switch (`wait`). Unset, empty or `0` is off:
/// admission and the reply keep the bounds they had before the switch
/// existed. `1` waits, on the writer's own pools, within `wait`'s bounds.
/// Read only by the main role, and accepted only beside
/// `POLIS_API_POST_VOTES=1`; another value is a startup error.
pub(crate) const WAIT_SWITCH: &str = "POLIS_API_POST_VOTES_WAIT";

fn first_contact_switch() -> Result<bool> {
    match std::env::var(FIRST_CONTACT_SWITCH).ok().as_deref() {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("{FIRST_CONTACT_SWITCH} must be unset, 0 or 1"),
    }
}

/// The live writer's conversation list (`Conversations`): the codes of the
/// conversations where it may write votes, separated by commas. An empty or
/// unset list permits no writes. Revoked sessions still receive a 401.
/// Otherwise eligible unlisted votes receive a marked hand-back to Node.
/// A malformed list stops the process at startup with a message that names
/// this setting and never its value. Read only by the main
/// role, and only when `POLIS_API_POST_VOTES=1`: with the writer off, or in
/// observe mode, it is never read.
pub(crate) const CONVERSATIONS_SETTING: &str = "POLIS_API_POST_VOTES_CONVERSATIONS";

/// The reason a vote for a conversation the writer does not answer is handed
/// back: the one word the request's access line carries for it
/// (`HANDBACK_REASON`), which identifies the unlisted classification.
pub(crate) const UNLISTED: &str = "conversation_unlisted";
const PRIORITIES_OVER_BUDGET: &str = "priorities_over_budget";

/// The longest code a list may hold: the longest `request_reasoned` reads.
const CONVERSATION_CODE_MAX: usize = 100;

/// Which conversations' votes the live writer answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Conversations {
    /// These codes, exactly as the request names its conversation. Empty, it
    /// answers none. Another code of a listed conversation is not listed.
    Listed(std::collections::BTreeSet<String>),
}

impl Conversations {
    /// Reads `CONVERSATIONS_SETTING`'s value: None when it is unset.
    pub(crate) fn parse(value: Option<&str>) -> Result<Self> {
        Self::parse_setting(CONVERSATIONS_SETTING, value)
    }

    pub(crate) fn parse_setting(setting: &str, value: Option<&str>) -> Result<Self> {
        let malformed = || {
            anyhow::anyhow!(
                "{setting} must be unset, empty, or conversation codes (ASCII letters and digits, at most {CONVERSATION_CODE_MAX} each) separated by commas, each named once"
            )
        };
        let value = match value {
            None | Some("") => return Ok(Self::Listed(Default::default())),
            Some(value) => value,
        };
        let mut codes = std::collections::BTreeSet::new();
        for code in value.split(',') {
            let shaped = !code.is_empty()
                && code.len() <= CONVERSATION_CODE_MAX
                && code.bytes().all(|b| b.is_ascii_alphanumeric());
            if !shaped || !codes.insert(code.to_owned()) {
                return Err(malformed());
            }
        }
        Ok(Self::Listed(codes))
    }

    /// `CONVERSATIONS_SETTING` from the environment. A value that is not
    /// UTF-8 is malformed, never read as unset.
    fn from_env() -> Result<Self> {
        match std::env::var(CONVERSATIONS_SETTING) {
            Ok(value) => Self::parse(Some(&value)),
            Err(std::env::VarError::NotPresent) => Self::parse(None),
            Err(std::env::VarError::NotUnicode(_)) => Self::parse(Some(",")),
        }
    }

    /// What `/health` says of the list: its mode and, for a list, how many
    /// codes it names. Never a code.
    pub(crate) fn health(&self) -> Js {
        let mut body = js::Obj::new();
        let Self::Listed(codes) = self;
        let mode = if codes.is_empty() { "none" } else { "list" };
        body.set("mode", Js::Str(mode.into()));
        body.set("count", Js::Num(codes.len() as f64));
        Js::Obj(body)
    }

    /// Whether the writer answers a vote for the conversation `code` names.
    pub(crate) fn answers(&self, code: &str) -> bool {
        let Self::Listed(codes) = self;
        codes.contains(code)
    }

    /// A list of `codes`, for the tests that build a writer by hand.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn of(codes: &[&str]) -> Self {
        Self::Listed(codes.iter().map(|code| (*code).to_owned()).collect())
    }
}

tokio::task_local! {
    /// The live writer's own reason for a hand-back, for the request's access
    /// line (`route::handle`): only `UNLISTED` is recorded. A fixed word: never
    /// the conversation, the participant or the vote.
    pub(crate) static HANDBACK_REASON: std::cell::Cell<Option<&'static str>>;
}

/// Records `reason` for the request's access line; outside a request (a test
/// that calls the handler directly) nothing is recorded.
fn name_handback(reason: &'static str) {
    let _ = HANDBACK_REASON.try_with(|cell| cell.set(Some(reason)));
}

/// The first contact signs the tokens this writer later verifies. A signing
/// key that is not the pair of the verifier's public key would issue tokens
/// the writer itself refuses, so startup proves the two agree: a token signed
/// with `keys` must verify with `verifier`. The error names the settings and
/// never a key.
pub(crate) fn signer_matches_verifier(
    keys: &polis_auth::keys::Keys,
    verifier: &participant::Verifier,
    issuer: &str,
    audience: &str,
) -> Result<()> {
    const CODE: &str = "startupcheck";
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let token = polis_auth::participant_mint::mint(
        keys,
        polis_auth::participant_mint::Identity::anonymous(Uid(1)),
        CODE,
        polis_auth::Pid(0),
        issuer,
        audience,
        || now,
    )
    .map_err(|_| {
        anyhow::anyhow!(
            "{FIRST_CONTACT_SWITCH}=1: the participant signing key (JWT_PRIVATE_KEY or JWT_PRIVATE_KEY_PATH) cannot sign a participant token"
        )
    })?;
    anyhow::ensure!(
        verifier
            .verify_unobserved(&format!("Bearer {token}"), CODE, now)
            .is_some(),
        "{FIRST_CONTACT_SWITCH}=1: the participant signing key (JWT_PRIVATE_KEY or JWT_PRIVATE_KEY_PATH) does not match the public key the vote writer verifies with (POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE when set, otherwise JWT_PUBLIC_KEY or JWT_PUBLIC_KEY_PATH): every token it issued would be refused"
    );
    Ok(())
}

pub(crate) enum Configured {
    Off,
    Live(Writer),
    Observe(Observer),
}

/// The vote writer this process's role builds. The main role builds the live
/// writer for `1` and refuses `observe`; the shadow role builds the observe
/// writer for `observe` and refuses `1`. Both modes share every startup
/// condition below. Both verify participant tokens with the key in
/// POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE when that is set, and otherwise with
/// the participant keys the process loaded at startup (the container that
/// runs this has no key file; the participant reads use the same keys).
pub(crate) fn configure(
    role: crate::shadow::Role,
    keys: Option<&polis_auth::keys::Keys>,
) -> Result<Configured> {
    configure_with(role, keys, config::Diagnostics::Service)
}

pub(crate) fn configure_with(
    role: crate::shadow::Role,
    keys: Option<&polis_auth::keys::Keys>,
    diagnostics: config::Diagnostics,
) -> Result<Configured> {
    let switch = switch()?;
    // Identity is observed only beside the vote observer, in the shadow role.
    // The main role never reads its switch.
    let observe_identity = role == crate::shadow::Role::Shadow && identity::switch()?;
    anyhow::ensure!(
        !observe_identity || switch == Switch::Observe,
        "{}=observe requires POLIS_API_POST_VOTES=observe",
        identity::SWITCH
    );
    // The live writer's identity switch: never read by the shadow role.
    let identity_no_write = role == crate::shadow::Role::Main
        && identity_no_write_switch()
            .map_err(|e| diagnostics.input(IDENTITY_NO_WRITE_SWITCH, e))?;
    anyhow::ensure!(
        !identity_no_write || switch == Switch::Live,
        diagnostics.input(
            IDENTITY_NO_WRITE_SWITCH,
            anyhow::anyhow!("{IDENTITY_NO_WRITE_SWITCH}=1 requires POLIS_API_POST_VOTES=1")
        )
    );
    // The first-contact switch: never read by the shadow role.
    let first_contact = role == crate::shadow::Role::Main
        && first_contact_switch().map_err(|e| diagnostics.input(FIRST_CONTACT_SWITCH, e))?;
    anyhow::ensure!(
        !first_contact || identity_no_write,
        diagnostics.input(FIRST_CONTACT_SWITCH, anyhow::anyhow!("{FIRST_CONTACT_SWITCH}=1 requires {IDENTITY_NO_WRITE_SWITCH}=1 and POLIS_API_POST_VOTES=1"))
    );
    // The wait switch: never read by the shadow role.
    let waiting = role == crate::shadow::Role::Main
        && wait::switch(WAIT_SWITCH).map_err(|e| diagnostics.input(WAIT_SWITCH, e))?;
    anyhow::ensure!(
        !waiting || switch == Switch::Live,
        diagnostics.input(
            WAIT_SWITCH,
            anyhow::anyhow!("{WAIT_SWITCH}=1 requires POLIS_API_POST_VOTES=1")
        )
    );
    let admission_limits = |limits: db::Limits| {
        if waiting {
            wait::admission_reads(limits)
        } else {
            limits
        }
    };
    match (role, switch) {
        (_, Switch::Off) => return Ok(Configured::Off),
        (crate::shadow::Role::Main, Switch::Observe) => anyhow::bail!(
            "POLIS_API_POST_VOTES=observe is accepted only by the shadow role (POLIS_API_ROLE=shadow)"
        ),
        (crate::shadow::Role::Shadow, Switch::Live) => anyhow::bail!(
            "the shadow role never builds the live vote writer: POLIS_API_POST_VOTES=1 is refused there"
        ),
        _ => {}
    }
    // Topical selection: observe keeps its literal-zero pin; live accepts any
    // explicit finite ratio in [0, 1] and hands back votes with a saved agenda
    // row unless the setting is literally "0". An absent setting never disables
    // the check. Translation remains required explicitly off.
    let hand_back_topic_selections = match switch {
        Switch::Observe => {
            anyhow::ensure!(
                std::env::var("TOPICAL_COMMENT_RATIO").ok().as_deref() == Some("0"),
                diagnostics.input(
                    "TOPICAL_COMMENT_RATIO",
                    anyhow::anyhow!(
                        "post votes observe requires literal zero for TOPICAL_COMMENT_RATIO"
                    )
                )
            );
            false
        }
        Switch::Live => {
            topical_selection_handback(std::env::var("TOPICAL_COMMENT_RATIO").ok().as_deref())
                .map_err(|e| diagnostics.input("TOPICAL_COMMENT_RATIO", e))?
        }
        Switch::Off => unreachable!(),
    };
    anyhow::ensure!(
        std::env::var("SHOULD_USE_TRANSLATION_API").ok().as_deref() == Some("false"),
        diagnostics.input(
            "SHOULD_USE_TRANSLATION_API",
            anyhow::anyhow!("post votes requires SHOULD_USE_TRANSLATION_API=false")
        )
    );
    let dsn = std::env::var("POLIS_API_POST_VOTES_DATABASE_URL")
        .context("post votes requires an explicit primary database")
        .map_err(|e| diagnostics.input("POLIS_API_POST_VOTES_DATABASE_URL", e))?;
    let key =
        match std::env::var("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE")
            .ok()
            .filter(|path| !path.is_empty())
        {
            Some(path) => Some(std::fs::read(path).map_err(|e| {
                diagnostics.input("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", e.into())
            })?),
            None => None,
        };
    let jwt_setting = |name| -> Result<String> {
        let value = std::env::var(name).map_err(|e| diagnostics.input(name, e.into()))?;
        if diagnostics == config::Diagnostics::Writer && value.is_empty() {
            return Err(config::Setting(name).into());
        }
        Ok(value)
    };
    let issuer = jwt_setting("POLIS_JWT_ISSUER")?;
    let audience = jwt_setting("POLIS_JWT_AUDIENCE")?;
    let verifier_setting = if key.is_some() {
        "POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE"
    } else {
        "JWT_PUBLIC_KEY"
    };
    let verifier = match (key, keys) {
        (Some(key), _) => participant::Verifier::new(&key, &issuer, &audience),
        (None, Some(keys)) => keys.verifier(&issuer, &audience),
        (None, None) => return Err(diagnostics.input(verifier_setting, anyhow::anyhow!(
            "post votes requires the participant public key: POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE, or the participant keys the process loads (JWT_PUBLIC_KEY or JWT_PUBLIC_KEY_PATH)"
        ))),
    }
    .context("invalid participant verifier configuration")
    .map_err(|e| diagnostics.input(verifier_setting, e))?;
    let admins: Vec<i32> =
        serde_json::from_str(&std::env::var("ADMIN_UIDS").unwrap_or_else(|_| "[]".into()))
            .map_err(|e| diagnostics.input("ADMIN_UIDS", e.into()))?;
    let priorities = Arc::new(writer_priorities::Cache::with_max_bytes(
        writer_priorities::max_bytes_from_env()
            .map_err(|e| diagnostics.input("POLIS_API_WRITER_PRIORITIES_CACHE_BYTES", e))?,
    ));
    if switch == Switch::Observe {
        // Observe never calls db::Pool::writer: both pools are read-only
        // sessions, and there is no notification pool.
        let mut observer = Observer::new(
            verifier,
            db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-vote-reads/1")?,
                read_limits(),
            ),
            db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-vote-shadow-readback/1")?,
                observe::readback_limits(),
            ),
            admins,
            priorities,
        );
        if observe_identity {
            // A third read-only pool, of its own: an identity decision never
            // takes an admission slot or the vote read-back's connection.
            observer.identity = Some(Box::new(identity::IdentityObserver::new(db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-vote-shadow-identity/1")?,
                identity::limits(),
            ))));
        }
        observer.compare = observe::compare_from_env()?;
        return Ok(Configured::Observe(observer));
    }
    // The live writer's conversation list: read only here, after observe mode
    // has returned, so neither observe mode nor a writer that is off reads it.
    let conversations =
        Conversations::from_env().map_err(|e| diagnostics.input(CONVERSATIONS_SETTING, e))?;
    let first_contact = if first_contact {
        let keys = polis_auth::keys::Keys::from_env().map_err(|error| match diagnostics {
            config::Diagnostics::Service => anyhow::anyhow!("{FIRST_CONTACT_SWITCH}=1: {error:?}"),
            config::Diagnostics::Writer => config::Setting(error.setting()).into(),
        })?;
        anyhow::ensure!(
            keys.private_key().is_some(),
            diagnostics.input("JWT_PRIVATE_KEY", anyhow::anyhow!("{FIRST_CONTACT_SWITCH}=1 requires the participant signing key (JWT_PRIVATE_KEY or JWT_PRIVATE_KEY_PATH)"))
        );
        signer_matches_verifier(&keys, &verifier, &issuer, &audience)
            .map_err(|e| diagnostics.input("JWT_PRIVATE_KEY", e))?;
        Some(FirstContact {
            pool: db::Pool::writer(
                first_contact_connector(
                    diagnostics.connector(&dsn, "polis-api-vote-first-contact/1")?,
                ),
                first_contact_limits(),
            ),
            looks: db::Pool::new(
                diagnostics.connector(&dsn, "polis-api-vote-commit-looks/1")?,
                commit_look_limits(),
            ),
            keys: Arc::new(keys),
            issuer: issuer.clone(),
            audience: audience.clone(),
        })
    } else {
        None
    };
    Ok(Configured::Live(Writer {
        slots: Arc::default(),
        pool: db::Pool::writer(
            diagnostics.connector(&dsn, "polis-api-post-votes/1")?,
            writer_limits(),
        ),
        background: NotificationPool::new(db::Pool::writer(
            diagnostics.connector(&dsn, "polis-api-vote-notifications/1")?,
            db::Limits {
                size: 2,
                acquire_timeout: Duration::from_millis(100),
                statement_timeout: Duration::from_millis(1000),
                max_lifetime: Duration::from_secs(300),
            },
        )),
        verifier,
        reads: db::Pool::new(
            diagnostics.connector(&dsn, "polis-api-vote-reads/1")?,
            admission_limits(read_limits()),
        ),
        admins,
        priorities,
        follow_on: Arc::new(FollowOnLane::default()),
        identity_no_write,
        identity_reads: if identity_no_write {
            Some(db::Pool::new(
                diagnostics.connector(&dsn, "polis-api-vote-identity-reads/1")?,
                admission_limits(identity_read_limits()),
            ))
        } else {
            None
        },
        first_contact,
        wait: waiting,
        conversations,
        hand_back_topic_selections,
    }))
}

/// What admission uses, from the live writer or the observe writer.
struct Admission<'a> {
    verifier: &'a participant::Verifier,
    reads: &'a Arc<db::Pool>,
    admins: &'a [i32],
    priorities: &'a Arc<writer_priorities::Cache>,
    follow_on: &'a Arc<FollowOnLane>,
    /// The live writer's identity switch; always false in observe mode.
    identity: bool,
    /// The identity reads' pool; always None in observe mode.
    identity_reads: Option<&'a Arc<db::Pool>>,
    /// The live writer's first-contact switch; always false in observe mode.
    first_contact: bool,
    /// The live writer's conversation list; always None in observe mode.
    conversations: Option<&'a Conversations>,
    /// Hand back votes whose resolved member has a topic agenda row; always
    /// false when `TOPICAL_COMMENT_RATIO` is literal `"0"` or in observe mode.
    check_topic_selections: bool,
    /// How long admission may take: `ADMISSION_DEADLINE`, or with the wait
    /// switch `wait::ADMISSION`.
    deadline: Duration,
}

fn request(req: &Request) -> Option<(String, contract::Request)> {
    request_reasoned(req).ok()
}

/// `request`, with the reason a request is handed back. The checks and their
/// results are the same; observe mode records the reason.
fn request_reasoned(req: &Request) -> Result<(String, contract::Request), &'static str> {
    if req.method != "POST" {
        return Err("shape_method");
    }
    if req.query().is_some_and(|q| !q.is_empty()) {
        return Err("shape_query");
    }
    if req.body.len() > MAX_BODY_BYTES {
        return Err("shape_size");
    }
    if req.headers.get("content-encoding").is_some() {
        return Err("shape_encoding");
    }
    // The three forms the clients send, each of which Node parses as UTF-8
    // JSON. The upper-case one is the jQuery participation client's
    // `charset=utf-8` as a browser's XMLHttpRequest sends it: for a string
    // body it rewrites the charset value to `UTF-8`.
    if !matches!(
        req.headers.get("content-type"),
        Some(
            "application/json"
                | "application/json; charset=utf-8"
                | "application/json; charset=UTF-8"
        )
    ) {
        return Err("shape_content_type");
    }
    let value: serde_json::Value = serde_json::from_slice(&req.body).map_err(|_| "shape_json")?;
    let obj = value.as_object().ok_or("shape_json")?;
    if obj.keys().any(|k| {
        !matches!(
            k.as_str(),
            "conversation_id"
                | "tid"
                | "vote"
                | "starred"
                | "high_priority"
                | "lang"
                | "pid"
                | "agid"
        )
    }) {
        return Err("shape_keys");
    }
    // Node ignores body pid/agid. The field codec discards them too; only the
    // verified token and resolved membership may identify the voter.
    let raw: contract::Request = serde_json::from_value(value).map_err(|_| "shape_json")?;
    let cid = raw
        .conversation_id
        .as_ref()
        .and_then(|v| contract::string(v, 100))
        .ok_or("shape_conversation_id")?;
    if cid.is_empty() || !cid.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("shape_conversation_id");
    }
    Ok((cid, raw))
}

/// The body keys that name an external id. Node's vote route parses only
/// `xid` (`want("xid", getStringLimitLength(1, 999))`); the profile keys are
/// not parsed there and change nothing.
const EXTERNAL_ID_KEYS: [&str; 4] = ["xid", "x_name", "x_profile_image_url", "x_email"];

/// `request_reasoned` with the identity switch on: the four external-id keys
/// are taken out of the body before the same checks, and the external id the
/// body names is returned. An external id Node's parser would refuse, or one
/// that is only whitespace, is handed back for Node to answer.
fn request_identity(
    req: &Request,
) -> Result<(String, contract::Request, Option<String>), &'static str> {
    match request_reasoned(req) {
        Err("shape_keys") => {}
        other => return other.map(|(cid, raw)| (cid, raw, None)),
    }
    let value: serde_json::Value = serde_json::from_slice(&req.body).map_err(|_| "shape_json")?;
    let mut object = value.as_object().ok_or("shape_json")?.clone();
    if !EXTERNAL_ID_KEYS.iter().any(|key| object.contains_key(*key)) {
        return Err("shape_keys");
    }
    let xid = object.get("xid").cloned();
    for key in EXTERNAL_ID_KEYS {
        object.remove(key);
    }
    let rest = Request {
        method: req.method.clone(),
        target: req.target.clone(),
        headers: req.headers.clone(),
        body: serde_json::to_vec(&serde_json::Value::Object(object)).map_err(|_| "shape_json")?,
    };
    let (cid, raw) = request_reasoned(&rest)?;
    let xid = match xid {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => match contract::string(&value, 999) {
            Some(xid)
                if !matches!(
                    join::Identity::without_token(Some(&xid)),
                    join::Identity::Anonymous
                ) =>
            {
                Some(xid)
            }
            _ => return Err("xid_parameter"),
        },
    };
    Ok((cid, raw, xid))
}

pub(crate) fn eligible(app: &App, req: &Request) -> bool {
    // Cookies neither authenticate nor disqualify a caller. handle still
    // requires a supported verified Bearer and membership before dispatch.
    (app.post_votes.is_some() || app.post_votes_observe.is_some())
        && eligible_request(
            req,
            app.post_votes.as_ref().is_some_and(|w| w.identity_no_write),
            app.production,
            app.dev_mode || app.use_network_host,
        )
}

fn eligible_request(req: &Request, identity: bool, production: bool, local: bool) -> bool {
    production
        && (local || req.headers.get("x-forwarded-proto") == Some("https"))
        && if identity {
            request_identity(req).is_ok()
        } else {
            request(req).is_some()
        }
}

#[derive(Clone)]
struct Admitted {
    zid: i32,
    pid: i32,
    uid: i32,
    active: bool,
    // Retain the validated generation until the dispatched work completes.
    _priority_lease: Option<Arc<writer_priorities::Weights>>,
    stored_plan: Option<Result<PostPlan, Draw>>,
    priorities: Arc<writer_priorities::Cache>,
    follow_on: Arc<FollowOnLane>,
}

fn read_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

#[cfg(all(test, feature = "db-tests"))]
// The narrow-read isolation test uses the production snapshot query and returns
// its raw representation so its existing byte assertions remain unchanged.
fn priorities(c: &mut Client, zid: i32, env: &str) -> Result<Option<Js>> {
    Arc::new(writer_priorities::Cache::default())
        .snapshot(c, zid, env)?
        .raw_for_test()
}

/// Who a request is, as admission reads it.
enum Caller {
    /// A participant token for this conversation that is not an external
    /// id's: the only caller when the identity switch is off.
    Member(participant::Verified),
    /// Identity switch on: an external-id token for this conversation, for
    /// the external id it is bound to.
    Xid {
        member: participant::Verified,
        xid: String,
    },
    /// Identity switch on: no token, and the external id the body names.
    /// Only Node's refusals before any write are answered; the rest is
    /// handed back.
    Tokenless(Option<String>),
    /// First-contact switch on: no token and no external id, or an
    /// anonymous participant token for another conversation code (`other`,
    /// the token's code). A new person either way. Admission's reads decide;
    /// a first contact is written only after the fields.
    FirstContact { other: Option<String> },
    /// First-contact switch on: a signed-in account's participant token for
    /// another conversation code (`other`), and no external id. The account
    /// keeps its user and gets a participant in this conversation.
    Account { uid: Uid, other: String },
}

/// The person a first contact creates: for a signed-in account its user and
/// subject (a standard-user token); None, a new anonymous user. The code the
/// token names is read when the person is created (`create`), as Node reads
/// it when it signs: not the code the request used.
struct NewParticipant {
    account: Option<(Uid, String)>,
    /// A member whose participant row is gone (`rejoin_turn`): the token's
    /// user, kept, with a new participant. An anonymous member's new token is
    /// anonymous; a signed-in member's is `account`'s.
    user: Option<Uid>,
}

/// Whether a token issued for conversation code `code` is for the
/// conversation `zid`, as Node decides it: by resolved conversation, so an
/// alias of the same conversation is the same one. A code that resolves to
/// nothing is another conversation.
fn token_names(c: &mut Client, code: &str, zid: i32) -> Result<bool> {
    Ok(db::zid_for_conversation_id(c, code)? == Some(zid))
}

/// A request admission does not admit: handed back for its reason, or
/// answered with Node's refusal (status and code) before anything is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Turned {
    Back(&'static str),
    Answer(u16, &'static str),
    /// A first contact: nobody exists and nothing is written yet. Whether
    /// the conversation is open, read in the same admission.
    FirstContact {
        zid: i32,
        active: bool,
    },
    /// A member token whose participant row is gone (`rejoin_turn`): a new
    /// participant for the token's user, written as a first contact is, after
    /// the fields and the open check, with a new token in the reply.
    Rejoin {
        zid: i32,
        active: bool,
    },
    /// A member token with no row of its own, found on the members' pool:
    /// `prepare` gives the members' connection back and decides the rejoin
    /// (`rejoin_turn`) on the identity pool. Never leaves `prepare`.
    RowGone {
        zid: i32,
    },
}

/// The refusals Node's participant middleware answers for a request with no
/// token before it creates anybody. `polis_auth::admission` makes them in
/// Node's order; any other decision is handed back.
const TOKENLESS_REFUSALS: [&str; 4] = [
    "polis_err_xid_not_allowed",
    "polis_err_xid_required",
    TREEVITE_REFUSAL,
    "polis_err_xid_owner_account",
];

/// Node's refusal of a request with no token into a Treevite conversation
/// by someone who is not yet a member. Answered only where Node creates
/// nobody before it (`decided`).
const TREEVITE_REFUSAL: &str = "polis_err_treevite_auth_required";

/// The server-side bounds of the tokenless decision's read-only snapshot,
/// within the admission deadline.
const TOKENLESS_BOUNDS: join::Bounds = join::Bounds {
    statement: Duration::from_millis(100),
    lock: Duration::from_millis(100),
    idle: Duration::from_millis(250),
    transaction: Duration::from_millis(250),
};

/// Admission's reads. A refusal is Ok(Err(turned)); with the identity switch
/// off every one is handed back.
#[cfg(all(test, feature = "db-tests"))]
#[allow(clippy::too_many_arguments)]
fn admit(
    c: &mut Client,
    cid: &str,
    caller: &Caller,
    identity_on: bool,
    first_contact: bool,
    check_topic_selections: bool,
    admins: &[i32],
    env: &str,
    cache: Arc<writer_priorities::Cache>,
    follow_on: Arc<FollowOnLane>,
) -> Result<Result<(Admitted, writer_priorities::Snapshot), Turned>> {
    match admit_with_stored(
        c,
        cid,
        caller,
        identity_on,
        first_contact,
        check_topic_selections,
        admins,
        env,
        cache,
        None,
        follow_on,
    )? {
        Ok((admitted, Some(snapshot))) => Ok(Ok((admitted, snapshot))),
        Ok((_, None)) => anyhow::bail!("missing priority snapshot without stored weights"),
        Err(turned) => Ok(Err(turned)),
    }
}

#[allow(clippy::too_many_arguments)]
fn admit_with_stored(
    c: &mut Client,
    cid: &str,
    caller: &Caller,
    identity_on: bool,
    first_contact: bool,
    check_topic_selections: bool,
    admins: &[i32],
    env: &str,
    cache: Arc<writer_priorities::Cache>,
    stored_weights: Option<&crate::routing_weights::start::StoredScores>,
    follow_on: Arc<FollowOnLane>,
) -> Result<Result<(Admitted, Option<writer_priorities::Snapshot>), Turned>> {
    let Some(zid) = db::zid_for_conversation_id(c, cid)? else {
        return Ok(Err(Turned::Back("unknown_conversation")));
    };
    let identity = match caller {
        Caller::Member(identity) => identity,
        // Its account and the allow-list are checked after membership, below.
        Caller::Xid { member, .. } => member,
        Caller::Tokenless(xid) => {
            return Ok(Err(tokenless(c, zid, xid.as_deref(), admins, false)));
        }
        Caller::FirstContact { other } => {
            if let Some(code) = other
                && token_names(c, code, zid)?
            {
                return Ok(Err(Turned::Back("token_alias")));
            }
            return Ok(Err(first_contact_turn(
                c,
                zid,
                &join::Identity::Anonymous,
                admins,
            )?));
        }
        Caller::Account { uid, other } => {
            if token_names(c, other, zid)? {
                return Ok(Err(Turned::Back("token_alias")));
            }
            // The account test a member's standard-user token gets below.
            if c.query_one(
                "select coalesce(u.site_id is not null and u.site_id = owner_user.site_id, false)
                 from conversations c left join users owner_user on owner_user.uid=c.owner
                 left join users u on u.uid=$2 where c.zid=$1",
                &[&zid, &uid.0],
            )?
            .try_get::<_, bool>(0)?
            {
                return Ok(Err(Turned::Back("site_owner_standard_user")));
            }
            return Ok(Err(first_contact_turn(
                c,
                zid,
                &join::Identity::Account(*uid),
                admins,
            )?));
        }
    };

    // Node trusts a member token's participant number in a Treevite
    // conversation too; its Treevite check applies only to a request with none.
    let pid = if identity_on {
        participant::resolve_member(c, Zid(zid), identity)?
    } else {
        participant::resolve(c, Zid(zid), identity)?
    };
    let Some(pid) = pid else {
        // With the first-contact switch, a member token whose row is gone
        // may get a new row and a new token: identity work, decided by
        // `prepare` on the identity pool once this connection is back.
        if identity_on && first_contact && matches!(caller, Caller::Member(_)) {
            return Ok(Err(Turned::RowGone { zid }));
        }
        return Ok(Err(Turned::Back("not_a_participant")));
    };
    // A token's member is qualified before any answer is given for it: a
    // token whose row is gone, or is not the token's, has been handed back
    // above, whatever its account or the allow-list would say. A member's
    // account is then checked before the allow-list, as Node does.
    if let Caller::Xid { member, xid } = caller
        && let Err(turned) = xid_member(c, zid, member, xid, admins)?
    {
        return Ok(Err(turned));
    }
    let resolved_pid =
        i32::try_from(pid.0).map_err(|_| anyhow::anyhow!("participant id out of range"))?;
    let (row, has_topic_selections) = if check_topic_selections {
        let row = c.query_one(
            "select c.is_active, c.xid_required, c.use_xid_whitelist,
             u.site_id is not null and u.site_id = owner_user.site_id,
             exists (select 1 from topic_agenda_selections where zid = c.zid and pid = $3)
             from conversations c left join users owner_user on owner_user.uid=c.owner
             left join users u on u.uid=$2 where c.zid=$1",
            &[&zid, &identity.uid().0, &resolved_pid],
        )?;
        let has = row.try_get::<_, bool>(4)?;
        (row, has)
    } else {
        let row = c.query_one(
            "select c.is_active, c.xid_required, c.use_xid_whitelist,
         u.site_id is not null and u.site_id = owner_user.site_id
         from conversations c left join users owner_user on owner_user.uid=c.owner
         left join users u on u.uid=$2 where c.zid=$1",
            &[&zid, &identity.uid().0],
        )?;
        (row, false)
    };
    // The same three tests, in the same order, as one disjunction before.
    if identity.kind == participant::Kind::StandardUser
        && row.try_get::<_, Option<bool>>(3)?.unwrap_or(false)
    {
        return Ok(Err(Turned::Back("site_owner_standard_user")));
    }
    // Node refuses neither for a caller with a member token: a required
    // external id only stops a new user, and the allow-list applies only
    // where the external id is the identity (checked in `xid_member`).
    if !identity_on {
        if row.try_get::<_, Option<bool>>(1)?.unwrap_or(false) {
            return Ok(Err(Turned::Back("xid_required")));
        }
        if row.try_get::<_, Option<bool>>(2)?.unwrap_or(false) {
            return Ok(Err(Turned::Back("xid_allowlist")));
        }
    }
    if has_topic_selections {
        return Ok(Err(Turned::Back("topic_agenda_selections")));
    }
    let stored_plan = stored_weights.and_then(|scores| scores.post_plan(zid, env));
    let snapshot = if matches!(stored_plan, Some(Ok(_))) {
        None
    } else {
        match cache.snapshot(c, zid, env) {
            Err(error) if error.is::<writer_priorities::CacheOverBudget>() => {
                return Ok(Err(Turned::Back(PRIORITIES_OVER_BUDGET)));
            }
            result => Some(result?),
        }
    };
    Ok(Ok((
        Admitted {
            zid,
            pid: pid.0 as i32,
            uid: identity.uid().0,
            active: row.try_get::<_, Option<bool>>(0)?.unwrap_or(false),
            _priority_lease: None,
            stored_plan,
            priorities: cache,
            follow_on,
        },
        snapshot,
    )))
}

/// An external-id token's member, as Node checks it on every vote: the
/// signed user's account first (hybrid auth, `requireXidParticipantAccount`),
/// then the owner's allow-list (`_requireXidAllowed`). An account check that
/// cannot be read is handed back, never refused.
fn xid_member(
    c: &mut Client,
    zid: i32,
    member: &participant::Verified,
    xid: &str,
    admins: &[i32],
) -> Result<Result<(), Turned>> {
    let admin_uids: Vec<Uid> = admins.iter().copied().map(Uid).collect();
    let account = xid_account::Check {
        db: &mut PostgresLookup(c),
        admin_uids: &admin_uids,
    }
    .require_participant(member.uid());
    match account {
        Ok(()) => {}
        Err(xid_account::Refusal::Privileged(_)) => {
            return Ok(Err(Turned::Answer(403, "polis_err_xid_owner_account")));
        }
        Err(xid_account::Refusal::CheckFailed) => {
            return Ok(Err(Turned::Back("account_check_failed")));
        }
    }
    if !external_id_may_be_sent(c) {
        return Ok(Err(Turned::Back(EXTERNAL_ID_LOGGING)));
    }
    Ok(match join::xid_allowed(c, Zid(zid), xid)? {
        Some(true) => Ok(()),
        Some(false) => Err(Turned::Answer(403, "polis_err_xid_not_allowed")),
        None => Err(Turned::Back("unknown_conversation")),
    })
}

/// A first contact's admission: the decision for `identity` (a new anonymous
/// user, or a signed-in account), and, when it creates, whether the
/// conversation is open. Nothing is written.
pub(crate) fn first_contact_turn(
    c: &mut Client,
    zid: i32,
    identity: &join::Identity<'_>,
    admins: &[i32],
) -> Result<Turned> {
    Ok(match decided(c, zid, identity, admins, true) {
        Turned::FirstContact { .. } => {
            let row = c.query_one(
                "select coalesce(is_active,false),
                 coalesce(xid_required,false) or coalesce(use_xid_whitelist,false)
                 or coalesce(treevite_enabled,false)
                 from conversations where zid=$1",
                &[&zid],
            )?;
            let (active, rules) = (row.try_get::<_, bool>(0)?, row.try_get::<_, bool>(1)?);
            if !active && rules {
                // Closed, and an identity rule Node checks before it
                // creates anybody: Node answers that rule. Handed back.
                Turned::Back("no_token")
            } else {
                Turned::FirstContact { zid, active }
            }
        }
        turned => turned,
    })
}

/// A participant token, valid and for this conversation, whose participant row
/// is gone. The rule: a new participant for the token's user and a new token;
/// the vote is never stored under the number the token carries, and the old
/// votes stay where they are. Nothing is written here. Read on the identity
/// pool (`prepare`), never on a members' admission slot.
///
/// Against Node: Node's vote route stores the vote under the token's number,
/// which, numbers being the highest plus one, may by then be another
/// person's. Node's comment route creates the row, as this does, but issues
/// no new token (its middleware trusted the token's number), and it creates
/// the row before its closed check.
///
/// The rule holds in a conversation that requires external ids or keeps an
/// allow-list too: those rules stop a new user, and this user is known. Only a
/// row that is absent: a row with another number (the token is not that
/// row's), a user that no longer exists, or any decision but a first contact
/// for the user (Treevite, an account Node would not admit) stays handed back
/// as before. A closed conversation is refused first, with nothing written and
/// no token, as a first vote into a closed conversation is.
pub(crate) fn rejoin_turn(
    c: &mut Client,
    zid: i32,
    member: &participant::Verified,
    admins: &[i32],
) -> Result<Turned> {
    const GONE: Turned = Turned::Back("not_a_participant");
    let uid = member.uid();
    let row = c.query_one(
        "select exists(select 1 from participants where zid=$1 and uid=$2),
         exists(select 1 from users where uid=$2),
         coalesce((select u.site_id is not null and u.site_id = owner_user.site_id
                   from conversations c join users owner_user on owner_user.uid=c.owner
                   join users u on u.uid=$2 where c.zid=$1), false)",
        &[&zid, &uid.0],
    )?;
    let (has_row, user_exists, site_owner) = (
        row.try_get::<_, bool>(0)?,
        row.try_get::<_, bool>(1)?,
        row.try_get::<_, bool>(2)?,
    );
    if has_row || !user_exists {
        return Ok(GONE);
    }
    // The account test a member's standard-user token gets in `admit`.
    if member.kind == participant::Kind::StandardUser && site_owner {
        return Ok(Turned::Back("site_owner_standard_user"));
    }
    Ok(
        match first_contact_turn(c, zid, &join::Identity::Account(uid), admins)? {
            Turned::FirstContact { zid, active } => Turned::Rejoin { zid, active },
            _ => GONE,
        },
    )
}

/// A request with no token: what admission's participation entry decides, by
/// reads alone in one read-only snapshot. Node's refusals before any write
/// are answered; everything else (a first contact, which writes) goes back.
///
/// With `first_contact`, a decision to create a user and a participant is a
/// first contact (`Turned::FirstContact`, its `active` still to be read).
fn tokenless(
    c: &mut Client,
    zid: i32,
    xid: Option<&str>,
    admins: &[i32],
    first_contact: bool,
) -> Turned {
    let identity = join::Identity::without_token(xid);
    decided(c, zid, &identity, admins, first_contact && xid.is_none())
}

/// What admission's participation entry decides for `identity`, by reads
/// alone in one read-only snapshot. Node's refusals before any write are
/// answered. With `first_contact`, a decision to create (a user and a
/// participant for an anonymous identity, a participant for an account) is
/// a first contact; everything else goes back.
fn decided(
    c: &mut Client,
    zid: i32,
    identity: &join::Identity<'_>,
    admins: &[i32],
    first_contact: bool,
) -> Turned {
    let admin_uids: Vec<Uid> = admins.iter().copied().map(Uid).collect();
    let account = matches!(identity, join::Identity::Account(_));
    // The snapshot binds an external id as a parameter.
    if matches!(identity, join::Identity::Xid { .. }) && !external_id_may_be_sent(c) {
        return Turned::Back(EXTERNAL_ID_LOGGING);
    }
    let Ok(mut snapshot) = join::snapshot(c, &TOKENLESS_BOUNDS) else {
        return Turned::Back("admission_unavailable");
    };
    let decision = snapshot.decide(&join::Participation {
        zid: Zid(zid),
        identity,
        create_if_missing: true,
        admin_uids: &admin_uids,
    });
    snapshot.end();
    let Ok(decision) = decision else {
        return Turned::Back("admission_unavailable");
    };
    // Node makes the Treevite refusal only after it has created a user for a
    // request that names no external id, or one bound to nobody: that
    // refusal is Node's. It is answered only for an external id already
    // bound to a user here, where Node creates nobody.
    if matches!(decision.outcome, join::Outcome::Refused(refusal) if refusal.code == TREEVITE_REFUSAL)
        && !(matches!(identity, join::Identity::Xid { .. })
            && decision.xid == join::XidSeen::Bound
            && decision.uid().is_some())
    {
        return Turned::Back("treevite_new_user");
    }
    match decision.outcome {
        join::Outcome::Refused(refusal) if TOKENLESS_REFUSALS.contains(&refusal.code) => {
            Turned::Answer(refusal.status, refusal.code)
        }
        join::Outcome::CreateUserAndParticipant if first_contact && !account => {
            Turned::FirstContact { zid, active: false }
        }
        join::Outcome::CreateParticipant if first_contact && account => {
            Turned::FirstContact { zid, active: false }
        }
        // Admission refuses a closed conversation before its other rules;
        // Node creates first and then refuses. Rust refuses first, after the
        // fields (`admit` reads the rules the refusal did not reach).
        join::Outcome::Refused(refusal)
            if first_contact && refusal.code == "polis_err_conversation_is_closed" =>
        {
            Turned::FirstContact { zid, active: false }
        }
        _ if account => Turned::Back("account_not_created"),
        _ => Turned::Back("no_token"),
    }
}

/// The reason a request is handed back when its connection's logging
/// settings could write an external id into the server's log.
const EXTERNAL_ID_LOGGING: &str = "external_id_logging";

/// Whether an external id (or a first contact's referrer and origin,
/// `schedule_extended_info`) may be bound as a parameter on this connection:
/// the vote observer's rule (`identity::xid_lookup_rule`), with the settings read
/// on this connection for each request, so a setting changed after startup is
/// seen. Settings that cannot be read count as unsafe.
fn external_id_may_be_sent(c: &mut Client) -> bool {
    identity::read_rule(c) == Some(identity::XidLookup::Enabled)
}

#[cfg(all(test, feature = "db-tests"))]
fn next(
    c: &mut Client,
    a: &Admitted,
    env: &str,
    unit: f64,
    lang: Option<&str>,
) -> Result<Option<Js>> {
    next_selecting(c, a, env, unit, lang, None)
}

/// What observe mode records of a selection, in process. `voted` is the
/// statement the copied vote is on: it counts as voted, as it does after the
/// live writer's commit and after Node's insert, whether or not Node's commit
/// is visible. The statement numbers here (`voted`, `candidates`, `next_tid`)
/// never reach a line: the line carries how many candidates there were and
/// whether a next statement was selected.
#[derive(Debug, Default)]
pub(super) struct Selection {
    pub(super) voted: i32,
    pub(super) candidates: Vec<i32>,
    pub(super) weights_tick: Option<i64>,
    pub(super) next_tid: Option<i32>,
    pub(super) remaining: Option<i64>,
    pub(super) total: Option<i64>,
    /// The routing comparison asks for the weights (shadow only).
    pub(super) compare: bool,
    /// The weights the draw used, when `compare` asked for them.
    pub(super) weights: Option<observe::compare::DrawWeights>,
    /// The conversation, for the stored scores the comparison may draw from;
    /// 0, which is no conversation, until the shadow sets it.
    pub(super) zid: i32,
}

impl Selection {
    pub(super) fn new(voted: i32) -> Self {
        Self {
            voted,
            ..Self::default()
        }
    }
}

/// `next`. With `observed` None (live) the statements, their text and their
/// order are next's own. With Some, the voted statement leaves the candidates
/// and the remaining count, and the selection is recorded.
fn next_selecting(
    c: &mut Client,
    a: &Admitted,
    env: &str,
    unit: f64,
    lang: Option<&str>,
    observed: Option<&mut Selection>,
) -> Result<Option<Js>> {
    select_comment(c, a, env, unit, lang, observed, &mut None)
}

fn select_comment(
    c: &mut Client,
    a: &Admitted,
    env: &str,
    unit: f64,
    lang: Option<&str>,
    mut observed: Option<&mut Selection>,
    outcome: &mut Option<Draw>,
) -> Result<Option<Js>> {
    let strict = c
        .query_one(
            "select strict_moderation from conversations where zid=$1",
            &[&a.zid],
        )?
        .try_get::<_, Option<bool>>(0)?
        .unwrap_or(false);
    let moderation = if strict {
        "mod = 1".to_owned()
    } else {
        format!("mod != {REJECTED_COMMENT_MOD}")
    };
    let eligible = format!(
        "select tid from comments where zid=$1
         and tid not in (select tid from votes_latest_unique where zid=$1 and pid=$2)
         and active=true and {moderation} and velocity>0
         order by created"
    );
    let check_update =
        observed.is_none() && matches!(a.stored_plan, Some(Ok(PostPlan::Stored { .. })));
    let (mut tids, update) = if check_update {
        // Read both facts once with the eligible ids, after commit. ARRAY
        // preserves the query's order without repeating the facts per id.
        let row = c.query_one(
            &format!(
                "select array({eligible}),
                    (select array[math_tick,last_vote_timestamp] from math_main
                     where zid=$1 and math_env=$3 and math_tick>=0)"
            ),
            &[&a.zid, &a.pid, &env],
        )?;
        let update =
            row.try_get::<_, Vec<i64>>(1)
                .ok()
                .and_then(|values| match values.as_slice() {
                    &[tick, time] => Some((tick, time)),
                    _ => None,
                });
        (row.try_get::<_, Vec<i32>>(0)?, update)
    } else {
        let tids = c
            .query(&eligible, &[&a.zid, &a.pid])?
            .iter()
            .map(|row| row.try_get::<_, i32>("tid"))
            .collect::<Result<Vec<_>, _>>()?;
        (tids, None)
    };
    if let Some(observed) = observed.as_deref() {
        tids.retain(|tid| *tid != observed.voted);
    }
    let live_counts = |c: &mut Client| {
        c.query_one(
            "with v as (select * from votes_latest_unique where zid=$1 and pid=$2),
         c as (select * from get_visible_comments($1)),
         remaining as (select count(*) as n from c left join v on c.tid=v.tid where v.vote is null),
         total as (select count(*) as n from c)
         select remaining.n,total.n from remaining,total",
            &[&a.zid, &a.pid],
        )
    };
    let decode =
        |row: postgres::Row| -> Result<(i64, i64)> { Ok((row.try_get(0)?, row.try_get(1)?)) };
    enum Counts {
        Paired(Result<(i64, i64)>),
        Deferred(postgres::Row),
    }
    // Only a paired live draw needs counts up front. The vote is already
    // committed, so reuse this reading unchanged even if the draw refuses.
    let mut paired_counts = None;
    let stored_plan = match &a.stored_plan {
        _ if observed.is_some() || tids.is_empty() => None,
        Some(Ok(plan)) => Some(plan.for_draw(update)),
        Some(Err(reason)) => Some(Err(*reason)),
        None => None,
    };
    let stored_draw = match stored_plan {
        Some(Err(reason)) => {
            *outcome = Some(reason);
            None
        }
        Some(Ok(CachedPlan::Pair(plan))) => {
            let counts = decode(live_counts(c)?);
            let pick = crate::routing_weights::draw::paired_tid(
                plan,
                &tids,
                unit,
                counts.as_ref().ok().copied(),
            );
            *outcome = Some(Draw::outcome(pick, counts.as_ref().ok().copied()));
            paired_counts = Some(counts);
            pick.ok().map(|tid| (tid, None))
        }
        // Retain the original vote reply's position and random number for /1.
        Some(Ok(CachedPlan::Single(plan))) => {
            let pick = plan.draw(&tids, unit);
            if check_update {
                *outcome = Some(if pick.is_ok() {
                    Draw::Stored
                } else {
                    Draw::Refused
                });
            }
            pick.ok()
                .map(|draw| (tids[draw.drawn().index()], Some(draw.drawn().random_n())))
        }
        None => None,
    };
    let use_stored_only = stored_draw.is_some()
        || (observed.is_none() && tids.is_empty() && matches!(a.stored_plan, Some(Ok(_))));
    let (weights_tick, weights) = if use_stored_only {
        (None, None)
    } else {
        let snapshot = a.priorities.snapshot(c, a.zid, env)?;
        let tick = snapshot.tick();
        (tick, Some(snapshot.validate()?))
    };
    let counts = match (paired_counts, observed.as_deref()) {
        (Some(counts), _) => Counts::Paired(counts),
        (None, None) => Counts::Deferred(live_counts(c)?),
        (None, Some(observed)) => Counts::Deferred(c.query_one(
            "with v as (select * from votes_latest_unique where zid=$1 and pid=$2),
         c as (select * from get_visible_comments($1)),
         remaining as (select count(*) as n from c left join v on c.tid=v.tid where v.vote is null and c.tid <> $3),
         total as (select count(*) as n from c)
         select remaining.n,total.n from remaining,total",
            &[&a.zid, &a.pid, &observed.voted],
        )?),
    };
    if let Some(observed) = observed.as_deref_mut() {
        observed.candidates.clone_from(&tids);
        observed.weights_tick = weights_tick;
        if observed.compare
            && let Some(weights) = &weights
        {
            observed.weights = Some(observe::compare::DrawWeights(weights.clone()));
        }
    }
    if tids.is_empty() {
        return Ok(None);
    }
    let (chosen_tid, random) = match stored_draw {
        Some(pair) => pair,
        None => weights
            .as_deref()
            .context("missing fallback priority weights")?
            .select(&tids, unit)
            .map(|(index, random)| (tids[index], Some(random)))?,
    };
    let selected = c.query_one(
        "select * from comments where zid=$1 and tid=$2",
        &[&a.zid, &chosen_tid],
    )?;
    let mut row = comments::project(&selected)?
        .as_obj()
        .cloned()
        .context("invalid statement")?;
    if let Some(random) = random {
        row.set("randomN", Js::Num(random));
    }
    let (remaining, total) = match counts {
        Counts::Paired(counts) => counts?,
        Counts::Deferred(row) => decode(row)?,
    };
    row.set("remaining", Js::Num(remaining as f64));
    row.set("total", Js::Num(total as f64));
    if let Some(observed) = observed {
        observed.next_tid = Some(chosen_tid);
        observed.remaining = Some(remaining);
        observed.total = Some(total);
    }
    // Node skips the stored read entirely without a requested language. The
    // provider is disabled at startup; this follow-on never authorizes replay
    // of a committed vote.
    let translations = if lang.is_some_and(|lang| !lang.is_empty()) {
        // Optional translation failure keeps the selected statement, as Node
        // does. This SELECT uses the existing reads client/statement deadline,
        // after commit, with no provider, transaction or explicit lock.
        stored_translations(c, a.zid, chosen_tid).unwrap_or_default()
    } else {
        vec![]
    };
    row.set("translations", Js::Arr(translations));
    Ok(Some(Js::Obj(row)))
}

// Match next()'s candidate eligibility, not its total/remaining counts (which
// deliberately include muted comments). EXISTS stops at the first eligible row
// without sorting, materializing every id, reading priorities or translations.
fn exhausted(c: &mut Client, a: &Admitted) -> Result<bool> {
    let strict = c
        .query_one(
            "select strict_moderation from conversations where zid=$1",
            &[&a.zid],
        )?
        .try_get::<_, Option<bool>>(0)?
        .unwrap_or(false);
    let moderation = if strict {
        "mod = 1".to_owned()
    } else {
        format!("mod != {REJECTED_COMMENT_MOD}")
    };
    Ok(!c
        .query_one(
            &format!(
                "select exists(select 1 from comments where zid=$1
         and tid not in (select tid from votes_latest_unique where zid=$1 and pid=$2)
         and active=true and {moderation} and velocity>0)"
            ),
            &[&a.zid, &a.pid],
        )?
        .try_get::<_, bool>(0)?)
}

// Node's SELECT * returns all languages/sources, in database order. Preserve
// both that row order and column order; int8 values remain strings, as in pg.
fn stored_translations(c: &mut Client, zid: i32, tid: i32) -> Result<Vec<Js>> {
    c.query(
        "select * from comment_translations where zid = ($1) and tid = ($2);",
        &[&zid, &tid],
    )?
    .iter()
    .map(|row| {
        let mut out = js::Obj::new();
        for (index, column) in row.columns().iter().enumerate() {
            let value = match *column.type_() {
                postgres::types::Type::INT4 => row
                    .try_get::<_, Option<i32>>(index)?
                    .map(|n| Js::Num(f64::from(n))),
                postgres::types::Type::INT8 => row
                    .try_get::<_, Option<i64>>(index)?
                    .map(|n| Js::Str(n.to_string())),
                postgres::types::Type::VARCHAR | postgres::types::Type::TEXT => {
                    row.try_get::<_, Option<String>>(index)?.map(Js::Str)
                }
                _ => anyhow::bail!("unsupported translation column"),
            };
            out.set(column.name(), value.unwrap_or(Js::Null));
        }
        Ok(Js::Obj(out))
    })
    .collect()
}

#[path = "vote_slots.rs"]
mod vote_slots;
use vote_slots::{Attempt, VotePlan, VoteSlots};

enum Outcome {
    Success(DurableSuccess),
    Failure(u16, &'static str),
}

const TRANSACTION_BOUNDS: &str = "SET LOCAL lock_timeout='100ms';
         SET LOCAL statement_timeout FROM CURRENT;
         SET LOCAL idle_in_transaction_session_timeout='1s'";

#[cfg(all(test, feature = "db-tests"))]
fn append(c: &mut Client, a: &Admitted, fields: &ParsedFields) -> Result<AcceptedVote> {
    let mut tx = c
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::ReadCommitted)
        .start()?;
    // Keep the writer pool's statement bound (one second in production),
    // with local lock and idle bounds for the whole vote transaction.
    tx.batch_execute(TRANSACTION_BOUNDS)?;
    let vote = append_in_transaction(&mut tx, a, fields)?;
    // A failed acknowledgement cannot authorize a Node replay. Keep commit
    // errors distinct from statement rejections even if they carry SQLSTATE.
    if let Err(error) = tx.commit() {
        db::end_failed_commit(c);
        anyhow::bail!("vote commit acknowledgement unavailable: {error}");
    }
    Ok(vote)
}

fn append_in_transaction(
    tx: &mut postgres::Transaction<'_>,
    a: &Admitted,
    fields: &ParsedFields,
) -> Result<AcceptedVote> {
    append_choice(tx, a, fields, false, |_| Ok(()))
}

fn append_choice(
    tx: &mut postgres::Transaction<'_>,
    a: &Admitted,
    fields: &ParsedFields,
    nowait: bool,
    mut before_statement: impl FnMut(&mut postgres::Transaction<'_>) -> Result<()>,
) -> Result<AcceptedVote> {
    let storage = i16::try_from(contract::stored_vote(fields.vote))?;
    let tid = fields.tid as i32;
    // Establish a missing key so concurrent first votes serialize too. This
    // provisional row is invisible until commit and rolls back on any failure.
    before_statement(tx)?;
    let inserted = tx.execute(
        "insert into votes_latest_unique(zid,pid,tid,vote,weight_x_32767,modified)
         values($1,$2,$3,$4,0,now_as_millis())
         on conflict (zid,pid,tid) do nothing",
        &[&a.zid, &a.pid, &tid, &storage],
    )?;
    before_statement(tx)?;
    let latest = tx.query_one(
        if nowait {
            "select vote,modified from votes_latest_unique
             where zid=$1 and pid=$2 and tid=$3 for update nowait"
        } else {
            "select vote,modified from votes_latest_unique
             where zid=$1 and pid=$2 and tid=$3 for update"
        },
        &[&a.zid, &a.pid, &tid],
    )?;
    let replayed = inserted == 0 && latest.try_get::<_, Option<i16>>(0)? == Some(storage);
    let created = if replayed {
        latest.try_get(1)?
    } else {
        // The existing INSERT rule updates latest choice/time and retains its
        // weight. No history scan, participant lock or conversation lock.
        before_statement(tx)?;
        tx.query_one(
            "insert into votes(pid,zid,tid,vote,weight_x_32767,high_priority)
             values($1,$2,$3,$4,0,$5) returning created",
            &[&a.pid, &a.zid, &tid, &storage, &fields.high_priority],
        )?
        .try_get(0)?
    };
    Ok(AcceptedVote {
        tid,
        vote: fields.vote.wire(),
        created,
        replayed,
    })
}

fn star(c: &mut Client, a: &Admitted, fields: &ParsedFields, created: i64) -> Result<()> {
    if let Some(starred) = fields.starred {
        c.execute(
            "insert into stars(pid,zid,tid,starred,created) values($1,$2,$3,$4,$5)",
            &[
                &a.pid,
                &a.zid,
                &(fields.tid as i32),
                &i32::from(starred),
                &created,
            ],
        )?;
    }
    Ok(())
}

#[cfg(all(test, feature = "db-tests"))]
fn complete(
    c: &mut Client,
    a: &Admitted,
    env: &str,
    unit: f64,
    lang: Option<&str>,
) -> Result<contract::Success> {
    complete_reply(c, a, env, unit, lang).map(|(reply, _)| reply)
}

fn complete_reply(
    c: &mut Client,
    a: &Admitted,
    env: &str,
    unit: f64,
    lang: Option<&str>,
) -> Result<(contract::Success, Option<Draw>)> {
    let mut draw = None;
    let next_comment = select_comment(c, a, env, unit, lang, None, &mut draw)?
        .map(|next| {
            serde_json::value::RawValue::from_string(js::stringify(&next))
                .map(contract::NextComment)
        })
        .transpose()?;
    Ok((
        contract::Success {
            next_comment,
            current_pid: a.pid,
            auth: None,
        },
        draw,
    ))
}

#[cfg(test)]
#[path = "post_votes_tests.rs"]
mod tests;

fn notification_state(c: &mut Client, a: &Admitted) -> Result<()> {
    c.execute(
        "update participants set last_interaction=now_as_millis(),nsli=0 where zid=$1 and uid=$2",
        &[&a.zid, &a.uid],
    )?;
    Ok(())
}

/// A request admission accepted: an existing member of an open or closed
/// conversation, with valid fields.
struct Prepared {
    admitted: Admitted,
    fields: ParsedFields,
    res: Res,
    admission: Duration,
    /// When admission began: a first vote's wait is anchored to it
    /// (`first_contact_wait_until`).
    started: tokio::time::Instant,
    /// A first contact: who is to be created, and the conversation's code
    /// for the token. Nobody is written yet; `admitted` carries no
    /// participant until `create`.
    first_contact: Option<NewParticipant>,
}

/// A request handed back or refused before dispatch: the live answer, and the
/// reason observe mode records.
struct Refused {
    out: Outgoing,
    reason: &'static str,
    /// The member (zid, pid) when admission accepted the request.
    member: Option<(i32, i32)>,
    /// The fields, when they parsed and the conversation was closed.
    fields: Option<ParsedFields>,
    admission: Option<Duration>,
}

impl Refused {
    #[cfg_attr(test, track_caller)]
    fn handback(reason: &'static str) -> Box<Self> {
        Box::new(Self {
            out: route::bad_gateway(),
            reason,
            member: None,
            fields: None,
            admission: None,
        })
    }

    /// Node's answer to a request refused before anything is written.
    fn answered(out: Outgoing, reason: &'static str) -> Box<Self> {
        Box::new(Self {
            out,
            reason,
            member: None,
            fields: None,
            admission: None,
        })
    }
}

/// Everything before dispatch, for live and observe alike: the request
/// shape, the token, the admin refusal, admission under its deadline, the
/// fields, the tid range and the closed conversation.
async fn prepare(
    app: &App,
    writer: Admission<'_>,
    req: &Request,
    res: Res,
) -> Result<Prepared, Box<Refused>> {
    let stored_weights = if app.post_votes_observe.is_none() {
        app.post_votes_stored_weights.clone()
    } else {
        None
    };
    prepare_read_only(&app.math_env, writer, stored_weights, req, res, |res| {
        route::parameter_error(app, req, res)
    })
    .await
}

struct ClassifiedCaller {
    caller: Caller,
    account: Option<(Uid, String)>,
    rejoin: Option<NewParticipant>,
}

/// Pure in-memory caller classification shared by the private classify path
/// and `prepare_read_only`. Performs zero SQL and borrows no database pool.
#[allow(clippy::too_many_arguments)]
fn classify_caller(
    verifier: &participant::Verifier,
    admins: &[i32],
    identity: bool,
    first_contact: bool,
    auth: Option<&str>,
    cid: &str,
    named: Option<String>,
    now: u64,
) -> Result<ClassifiedCaller, &'static str> {
    let mut account = None;
    let mut rejoin = None;
    let caller = match auth {
        None if first_contact && named.is_none() => Caller::FirstContact { other: None },
        None if identity => Caller::Tokenless(named),
        None => return Err("no_token"),
        Some(auth) if identity => 'caller: {
            let mut deferred =
                |_: Uid| Ok::<Option<xid_account::Account>, polis_auth::Unavailable>(None);
            let scoped = verifier
                .verify_for_request(
                    auth,
                    cid,
                    named.as_deref(),
                    now,
                    &mut xid_account::Check {
                        db: &mut deferred,
                        admin_uids: &[],
                    },
                )
                .ok()
                .flatten();
            if first_contact
                && named.is_none()
                && let Some(scoped) = scoped.as_ref().filter(|s| !s.same_conversation())
            {
                let other = scoped.token_conversation().to_owned();
                match (scoped.kind, scoped.uid(), scoped.subject()) {
                    (participant::Kind::Anonymous, None, _) => {
                        break 'caller Caller::FirstContact { other: Some(other) };
                    }
                    (participant::Kind::StandardUser, Some(uid), Some(subject)) => {
                        if admins.contains(&uid.0) {
                            return Err("admin");
                        }
                        account = Some((uid, subject.to_owned()));
                        break 'caller Caller::Account { uid, other };
                    }
                    _ => {}
                }
            }
            let Some((member, xid)) = scoped
                .as_ref()
                .and_then(|scoped| Some((scoped.member()?, scoped.xid().map(str::to_owned))))
            else {
                return Err("token_refused");
            };
            match (member.kind, xid) {
                (participant::Kind::Xid, Some(xid)) => Caller::Xid { member, xid },
                (participant::Kind::Xid, None) => return Err("token_refused"),
                _ => {
                    let subject = scoped.as_ref().and_then(|s| s.subject());
                    rejoin = match (member.kind, subject) {
                        (participant::Kind::Anonymous, _) => Some(NewParticipant {
                            account: None,
                            user: Some(member.uid()),
                        }),
                        (participant::Kind::StandardUser, Some(subject)) => Some(NewParticipant {
                            account: Some((member.uid(), subject.to_owned())),
                            user: Some(member.uid()),
                        }),
                        _ => None,
                    };
                    Caller::Member(member)
                }
            }
        }
        Some(auth) => match verifier.verify(auth, cid, now) {
            Some(identity) => Caller::Member(identity),
            None => return Err("token_refused"),
        },
    };
    if let Caller::Member(identity) = &caller
        && admins.contains(&identity.uid().0)
    {
        return Err("admin");
    }
    Ok(ClassifiedCaller {
        caller,
        account,
        rejoin,
    })
}

async fn prepare_read_only(
    math_env: &str,
    writer: Admission<'_>,
    stored_weights: Option<Arc<crate::routing_weights::start::StoredScores>>,
    req: &Request,
    res: Res,
    parameter_error: impl FnOnce(Res) -> Outgoing,
) -> Result<Prepared, Box<Refused>> {
    let (cid, raw, named) = if writer.identity {
        request_identity(req)
    } else {
        request_reasoned(req).map(|(cid, raw)| (cid, raw, None))
    }
    .map_err(Refused::handback)?;
    // The conversation list, before this writer verifies the token, the
    // admin refusal and any connection: a vote for a conversation the live
    // writer does not list is handed back, marked, and Node answers it. The
    // route's revocation check has already run (`route::serve`), and runs
    // again before a 502 leaves (`route::revoked_rewrite`): a revoked
    // session is refused for any conversation. Observe mode has no list.
    if writer
        .conversations
        .is_some_and(|conversations| !conversations.answers(&cid))
    {
        return Err(Refused::handback(UNLISTED));
    }
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let ClassifiedCaller {
        caller,
        mut account,
        mut rejoin,
    } = classify_caller(
        writer.verifier,
        writer.admins,
        writer.identity,
        writer.first_contact,
        req.headers.get("authorization"),
        &cid,
        named,
        now,
    )
    .map_err(Refused::handback)?;
    // An ordinary member token's admission reads on the members' pool, as
    // before the identity switch existed. Every other caller reads on the
    // identity pool, whose work, finished or cut by the deadline, can never
    // hold a member's slot. A member token whose row is gone is identity work
    // too: its admission ends at the missing row, the members' connection goes
    // back to its pool, and the rejoin's reads (`rejoin_turn`) run on the
    // identity pool, inside the same admission deadline.
    let identity_pool = writer.identity_reads;
    let (pool, unavailable) = match (&caller, identity_pool) {
        (Caller::Member(_), _) => (writer.reads, "admission_unavailable"),
        (_, Some(identity_reads)) => (identity_reads, "identity_reads_unavailable"),
        (_, None) => return Err(Refused::handback("identity_reads_unconfigured")),
    };
    let caller = Arc::new(caller);
    let env = math_env.to_owned();
    let started = tokio::time::Instant::now();
    let admission = tokio::time::timeout(writer.deadline, async {
        let cache = writer.priorities.clone();
        let follow_on = writer.follow_on.clone();
        let identity_on = writer.identity;
        let first_contact_on = writer.first_contact;
        let check_topic_selections = writer.check_topic_selections;
        let admins = writer.admins.to_vec();
        let admit_caller = caller.clone();
        let admit_stored = stored_weights.clone();
        let prepared = pool
            .with(move |c| {
                admit_with_stored(
                    c,
                    &cid,
                    &admit_caller,
                    identity_on,
                    first_contact_on,
                    check_topic_selections,
                    &admins,
                    &env,
                    cache,
                    admit_stored.as_deref(),
                    follow_on,
                )
            })
            .await
            .map_err(|_| Turned::Back(unavailable))?;
        let prepared = match prepared {
            Err(Turned::RowGone { zid }) => {
                let Some(identity_pool) = identity_pool else {
                    return Err(Turned::Back("identity_reads_unconfigured"));
                };
                let admins = writer.admins.to_vec();
                let caller = caller.clone();
                let turned = identity_pool
                    .with(move |c| match &*caller {
                        Caller::Member(member) => rejoin_turn(c, zid, member, &admins),
                        _ => Ok(Turned::Back("not_a_participant")),
                    })
                    .await
                    .map_err(|_| Turned::Back("identity_reads_unavailable"))?;
                return Err(turned);
            }
            prepared => prepared,
        };
        let (mut admitted, snapshot) = prepared?;
        // Parsing, coalescing and shape validation hold no admission SQL
        // slot. A timed-out first caller can leave the generation warming,
        // but cannot retain a connection or dispatch a vote afterwards.
        if let Some(snapshot) = snapshot {
            admitted._priority_lease = Some(
                match tokio::task::spawn_blocking(move || snapshot.validate()).await {
                    Ok(Ok(weights)) => weights,
                    Ok(Err(error)) if error.is::<writer_priorities::CacheBusy>() => {
                        return Err(Turned::Back("priorities_busy"));
                    }
                    Ok(Err(error)) if error.is::<writer_priorities::CacheOverBudget>() => {
                        return Err(Turned::Back(PRIORITIES_OVER_BUDGET));
                    }
                    Ok(Err(_)) => return Err(Turned::Back("priorities_invalid")),
                    Err(_) => return Err(Turned::Back("admission_unavailable")),
                },
            );
        }
        Ok::<_, Turned>(admitted)
    })
    .await;
    let admission_time = started.elapsed();
    let mut first_contact = None;
    let admitted = match admission {
        Ok(Ok(admitted)) => admitted,
        // Nothing is written before the fields parse and the conversation is
        // found open, below: a first contact is refused first.
        Ok(Err(Turned::FirstContact { zid, active })) => {
            first_contact = Some(NewParticipant {
                account: account.take(),
                user: None,
            });
            Admitted {
                zid,
                pid: -1,
                uid: 0,
                active,
                _priority_lease: None,
                stored_plan: stored_weights
                    .as_deref()
                    .and_then(|scores| scores.post_plan(zid, math_env)),
                priorities: writer.priorities.clone(),
                follow_on: writer.follow_on.clone(),
            }
        }
        Ok(Err(Turned::Rejoin { zid, active })) => {
            let Some(new) = rejoin.take() else {
                let mut refused = Refused::handback("not_a_participant");
                refused.admission = Some(admission_time);
                return Err(refused);
            };
            first_contact = Some(new);
            Admitted {
                zid,
                pid: -1,
                uid: 0,
                active,
                _priority_lease: None,
                stored_plan: stored_weights
                    .as_deref()
                    .and_then(|scores| scores.post_plan(zid, math_env)),
                priorities: writer.priorities.clone(),
                follow_on: writer.follow_on.clone(),
            }
        }
        Ok(Err(Turned::RowGone { .. })) => {
            let mut refused = Refused::handback("not_a_participant");
            refused.admission = Some(admission_time);
            return Err(refused);
        }
        Ok(Err(Turned::Back(reason))) => {
            let mut refused = Refused::handback(reason);
            refused.admission = Some(admission_time);
            return Err(refused);
        }
        Ok(Err(Turned::Answer(status, code))) => {
            let mut refused = Refused::answered(
                route::fail_json(req, res, status, Js::Str(code.into())),
                code,
            );
            refused.admission = Some(admission_time);
            return Err(refused);
        }
        Err(_) => {
            let mut refused = Refused::handback("admission_timeout");
            refused.admission = Some(admission_time);
            return Err(refused);
        }
    };
    let member = first_contact
        .is_none()
        .then_some((admitted.zid, admitted.pid));
    let refused = |out, reason| {
        Box::new(Refused {
            out,
            reason,
            member,
            fields: None,
            admission: Some(admission_time),
        })
    };
    let fields = match raw.parse_fields() {
        Ok(fields) => fields,
        Err(_) => return Err(refused(parameter_error(res), "parameter")),
    };
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&fields.tid) {
        return Err(refused(route::bad_gateway(), "tid_range"));
    }
    if !admitted.active {
        let mut closed = refused(
            route::fail_json(
                req,
                res,
                403,
                Js::Str("polis_err_conversation_is_closed".into()),
            ),
            "closed",
        );
        closed.fields = Some(fields);
        return Err(closed);
    }
    Ok(Prepared {
        admitted,
        fields,
        res,
        admission: admission_time,
        started,
        first_contact,
    })
}

pub(crate) async fn handle(app: &App, req: &Request, res: Res) -> Outgoing {
    // A process holds one mode. Observe is checked first, so a copy can never
    // reach the live writer's dispatch.
    if let Some(observer) = &app.post_votes_observe {
        return observe::handle(app, observer, req, res).await;
    }
    let Some(writer) = &app.post_votes else {
        return route::bad_gateway();
    };
    let ingress = crate::http::REQUEST_START
        .try_with(|at| *at)
        .unwrap_or_else(|_| tokio::time::Instant::now());
    let Prepared {
        admitted,
        fields,
        res,
        admission: _,
        started,
        first_contact,
    } = match prepare(app, writer.admission(), req, res).await {
        Ok(prepared) => prepared,
        Err(refused) => {
            if refused.reason == UNLISTED {
                name_handback(UNLISTED);
            }
            return refused.out;
        }
    };
    // Once the process is stopping nothing more is dispatched: this vote is
    // handed back, marked, and nginx gives it to Node (`crate::shutdown`). A
    // first contact begins here too, before anything is written.
    let Some(active_dispatch) = ActiveDispatch::begin() else {
        return route::bad_gateway();
    };
    let receipt = Arc::new(Mutex::new(None));
    let fallback_star = fields.starred.is_some();
    #[cfg(all(test, feature = "db-tests"))]
    if let Some(observation) = &active_dispatch.observation {
        observation.lock().unwrap().receipt = Some(receipt.clone());
    }
    let lane = Dispatch {
        pool: writer.pool.clone(),
        reads: writer.reads.clone(),
        background: writer.background.clone(),
        env: app.math_env.clone(),
        unit: next_comment::draw(req),
        receipt: receipt.clone(),
        active_dispatch,
    };
    if let Some(new) = first_contact {
        let Some(first) = &writer.first_contact else {
            return route::bad_gateway();
        };
        return serve_first_contact(
            req, res, writer, first, new, lane, admitted, fields, started,
        )
        .await;
    }
    // Publish a receipt immediately after SQL acknowledges the vote
    // transaction commit. A disconnected caller cannot cancel the task. A
    // deadline without a receipt is explicitly unknown (202), never a failure
    // that nginx may replay.
    let fallback_pid = admitted.pid;
    let end = ingress + wait::VOTE_REPLY;
    let reply_deadline = if writer.wait {
        end
    } else {
        end.min(tokio::time::Instant::now() + DISPATCH_DEADLINE)
    };
    let plan = VotePlan::new(writer, ingress);
    let waiting = plan.waiting.clone();
    // Keep the existing stop counter through a blocked response write too.
    crate::http::hold_until_written(());
    let mut task = tokio::spawn(lane.run(admitted, fields, reply_deadline, plan));
    let mut answer = tokio::time::timeout_at(reply_deadline, &mut task).await;
    // Without WAIT keep the old one-second reply for ordinary dispatch.
    // A confirmed lock conflict gets the same protected wait either way.
    if answer.is_err() && !writer.wait && waiting.load(Ordering::Acquire) {
        answer = tokio::time::timeout_at(end, task).await;
    }
    match answer {
        Ok(Ok(Ok((Outcome::Success(body), draw)))) => accepted(req, res, body, draw),
        Ok(Ok(Ok((Outcome::Failure(status, code), _)))) => {
            route::fail_json(req, res, status, Js::Str(code.into()))
        }
        _ => {
            let vote = receipt.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(vote) = vote {
                accepted(req, res, degraded(fallback_pid, vote, fallback_star), None)
            } else {
                // A fixed body of two strings.
                let body = serde_json::to_string(&contract::UnknownAcceptance::new())
                    .unwrap_or_else(|_| r#"{"acceptance":"unknown","retry":"same_vote"}"#.into());
                route::json_text(req, res, 202, body)
            }
        }
    }
}

/// What a vote is dispatched with, gathered before the dispatch is spawned.
struct Dispatch {
    pool: Arc<db::Pool>,
    reads: Arc<db::Pool>,
    background: Arc<NotificationPool>,
    env: String,
    unit: f64,
    receipt: Arc<Mutex<Option<AcceptedVote>>>,
    active_dispatch: ActiveDispatch,
}

impl Dispatch {
    async fn run(
        self,
        admitted: Admitted,
        fields: ParsedFields,
        reply_deadline: tokio::time::Instant,
        plan: VotePlan,
    ) -> Result<(Outcome, Option<Draw>)> {
        dispatch_reply(
            self.pool,
            self.reads,
            self.background,
            admitted,
            fields,
            self.env,
            self.unit,
            self.receipt,
            reply_deadline,
            self.active_dispatch,
            plan,
        )
        .await
    }
}

/// How long a first vote's request waits for its answer: the first-contact
/// pool's acquire (100 ms), the transaction's own bound (2 s,
/// `FIRST_CONTACT_BOUNDS`) and 100 ms more. A commit is answered inside it.
/// It is no longer because a claimed COMMIT may then take the connection's
/// protocol bound (5 s, `db::Limits::connection_bounds`) and a second look,
/// and the whole answer must still come before nginx's read timeout for the
/// vote writer (`writer_reply_bounds_tests`). Past it the request hands the vote back only if it abandons it
/// before the worker claims its COMMIT (`FirstVoteOutcome::abandon`): a
/// transaction timeout cannot stop work that has not begun (a pool wait, a
/// lock wait, a task not yet scheduled). Once the worker has claimed it, the
/// request waits for the worker's outcome, which the transaction's bounds and
/// the first contact's connections (`first_contact_connector`) bound.
pub(crate) const FIRST_CONTACT_WAIT: Duration = Duration::from_millis(2200);

/// When a first vote's wait ends: `FIRST_CONTACT_WAIT` after the moment
/// admission is due to end without the wait switch (`ADMISSION_DEADLINE`
/// after it began), and never later than `FIRST_CONTACT_WAIT` from `now`.
/// An admission inside its ordinary bound leaves the wait as it was. A slower
/// one (with `POLIS_API_POST_VOTES_WAIT=1` admission may run to 1.5 s)
/// shortens it by as much, so a first vote's worst case is the same with the
/// switch on or off and stays inside nginx's read timeout
/// (`writer_reply_bounds_tests`). A shorter wait only hands back to Node a
/// vote its worker has not yet claimed: nothing is written twice or lost.
pub(crate) fn first_contact_wait_until(
    admission_started: tokio::time::Instant,
    now: tokio::time::Instant,
) -> tokio::time::Instant {
    (admission_started + ADMISSION_DEADLINE + FIRST_CONTACT_WAIT).min(now + FIRST_CONTACT_WAIT)
}

/// How long a first contact's connection may stay silent before it fails:
/// data sent and not acknowledged (`tcp_user_timeout`), or a peer that stops
/// answering keepalives (one second idle, then two probes a second apart). A
/// read after the worker claims its COMMIT then fails instead of waiting for
/// the operating system's own limits, which are minutes.
const FIRST_CONTACT_SILENCE: Duration = Duration::from_secs(3);
const FIRST_CONTACT_KEEPALIVE: Duration = Duration::from_secs(1);
const FIRST_CONTACT_KEEPALIVE_PROBES: u32 = 2;

/// The first contact's connector: `connector` with `FIRST_CONTACT_SILENCE`
/// on every connection it opens. Only the first contact's pool is built with
/// it; every other pool keeps its connector as it is.
pub(crate) fn first_contact_connector(connector: Connector) -> Connector {
    let bound = |mut config: Box<postgres::Config>| {
        config
            .tcp_user_timeout(FIRST_CONTACT_SILENCE)
            .keepalives(true)
            .keepalives_idle(FIRST_CONTACT_KEEPALIVE)
            .keepalives_interval(FIRST_CONTACT_KEEPALIVE)
            .keepalives_retries(FIRST_CONTACT_KEEPALIVE_PROBES);
        config
    };
    match connector {
        Connector::Tls(config, tls) => Connector::Tls(bound(config), tls),
        Connector::Plain(config) => Connector::Plain(bound(config)),
    }
}

const CLAIM_UNDECIDED: u8 = 0;
const CLAIM_ABANDONED: u8 = 1;
const CLAIM_COMMITTING: u8 = 2;

/// What became of a first vote's one transaction: written once, by the
/// worker's side (`Settler`), and read by the request.
#[derive(Clone)]
enum Settled {
    /// Rolled back, or never begun: nothing was written, and nothing ever
    /// will be. The reason, one word of a closed set.
    RolledBack(&'static str),
    /// The person and the vote were committed together. `confirmed` is the
    /// transaction's id when its COMMIT's acknowledgement was lost and the
    /// second look found it committed.
    Committed {
        person: Committed,
        confirmed: Option<i64>,
    },
    /// A COMMIT whose outcome cannot be told: the second look could not
    /// decide (`status`), or the worker ended after it claimed its COMMIT
    /// with no transaction id to ask about.
    Unresolved {
        transaction: Option<i64>,
        status: &'static str,
    },
}

impl Settled {
    /// The counter this outcome raises, if any. A plain commit raises none:
    /// the route counts the answer it gives.
    #[cfg(all(test, feature = "db-tests"))]
    fn counter(&self) -> Option<&'static str> {
        match self {
            Self::RolledBack(FIRST_CONTACT_COMMIT_ABORTED) => Some("aborted"),
            Self::RolledBack(_) => Some("handed_back"),
            Self::Committed {
                confirmed: Some(_), ..
            } => Some("confirmed"),
            Self::Committed {
                confirmed: None, ..
            } => None,
            Self::Unresolved {
                transaction: Some(_),
                ..
            } => Some("unresolved"),
            Self::Unresolved {
                transaction: None, ..
            } => Some("unknown"),
        }
    }

    fn count(&self, zid: i32) {
        match self {
            Self::RolledBack(FIRST_CONTACT_COMMIT_ABORTED) => first_contact_commit_aborted(zid),
            Self::RolledBack(reason) => first_contact_handed_back(reason, zid, None),
            Self::Committed {
                confirmed: Some(transaction),
                ..
            } => first_contact_commit_confirmed(zid, *transaction),
            Self::Committed {
                confirmed: None, ..
            } => {}
            Self::Unresolved {
                transaction: Some(transaction),
                status,
            } => first_contact_commit_unresolved(zid, *transaction, status),
            Self::Unresolved {
                transaction: None, ..
            } => first_contact_handed_back(FIRST_CONTACT_COMMIT_UNKNOWN, zid, None),
        }
    }
}

struct OutcomeState {
    /// `CLAIM_UNDECIDED`, `CLAIM_ABANDONED` (the request, or a worker that
    /// can no longer reach its COMMIT) or `CLAIM_COMMITTING` (the worker).
    claim: u8,
    outcome: Option<Settled>,
    /// The outcome, or the request's abandonment, has been counted.
    counted: bool,
    /// The request is gone, or answered by itself: the worker's side counts.
    unattended: bool,
}

/// A first vote's outcome: the one place its fate is decided and its
/// outcome written, under one lock. The request may hand the vote back as
/// nothing written only after it abandons the vote before the worker claims
/// its COMMIT; once the worker has claimed it, only the worker's outcome
/// answers the request. Every outcome is counted and logged exactly once: by
/// the request when it takes it, by the request's side when it is dropped
/// with the outcome there (`Attending`), or by the worker's side when the
/// request is gone.
struct FirstVoteOutcome {
    zid: i32,
    state: Mutex<OutcomeState>,
    settled: tokio::sync::watch::Sender<bool>,
    #[cfg(all(test, feature = "db-tests"))]
    observation: Option<tests::DispatchObservation>,
}

/// What the request's abandonment found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Abandon {
    /// Abandoned now: no work of this vote can commit any more, and the
    /// request counts the hand-back.
    Now,
    /// Already abandoned, or already settled without a commit: the outcome
    /// answers.
    Already,
    /// The worker claimed its COMMIT: its outcome answers.
    Claimed,
}

impl FirstVoteOutcome {
    fn new(
        zid: i32,
        #[cfg(all(test, feature = "db-tests"))] observation: Option<tests::DispatchObservation>,
    ) -> Arc<Self> {
        Arc::new(Self {
            zid,
            state: Mutex::new(OutcomeState {
                claim: CLAIM_UNDECIDED,
                outcome: None,
                counted: false,
                unattended: false,
            }),
            settled: tokio::sync::watch::Sender::new(false),
            #[cfg(all(test, feature = "db-tests"))]
            observation,
        })
    }

    fn lock(&self) -> impl std::ops::DerefMut<Target = OutcomeState> + '_ {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The request, when its wait has run out with no outcome.
    fn abandon(&self) -> Abandon {
        let mut state = self.lock();
        if state.claim == CLAIM_COMMITTING {
            Abandon::Claimed
        } else if state.outcome.is_some() || state.claim == CLAIM_ABANDONED {
            Abandon::Already
        } else {
            state.claim = CLAIM_ABANDONED;
            state.counted = true;
            state.unattended = true;
            Abandon::Now
        }
    }

    /// The worker, immediately before COMMIT: true when it may commit.
    fn commit(&self) -> bool {
        let mut state = self.lock();
        let may = state.claim == CLAIM_UNDECIDED && state.outcome.is_none();
        if may {
            state.claim = CLAIM_COMMITTING;
        }
        may
    }

    /// Whether the worker claimed its COMMIT: from then on the write has
    /// begun, and the vote is never handed to Node.
    fn committing(&self) -> bool {
        self.lock().claim == CLAIM_COMMITTING
    }

    /// The request: the outcome, and whether this caller counts it.
    fn take(&self) -> Option<(Settled, bool)> {
        let mut state = self.lock();
        let outcome = state.outcome.clone()?;
        let counts = !state.counted;
        state.counted = true;
        Some((outcome, counts))
    }

    fn peek(&self) -> Option<Settled> {
        self.lock().outcome.clone()
    }

    /// The person, when the vote was committed with its acknowledgement:
    /// what the task goes on from.
    fn committed_unconfirmed(&self) -> Option<Committed> {
        match self.peek()? {
            Settled::Committed {
                person,
                confirmed: None,
            } => Some(person),
            _ => None,
        }
    }

    /// The person's token, once the task has signed it, for a request that
    /// answers from the outcome.
    fn set_auth(&self, auth: &Option<contract::Auth>) {
        if let Some(Settled::Committed { person, .. }) = self.lock().outcome.as_mut() {
            person.auth.clone_from(auth);
        }
    }

    /// Waits until the outcome is written.
    async fn settled(&self) {
        let mut settled = self.settled.subscribe();
        let _ = settled.wait_for(|settled| *settled).await;
    }

    /// Writes the outcome, once: `decide` sees the state under the lock. The
    /// worker's side counts it when the request is gone.
    fn write(&self, decide: impl FnOnce(&mut OutcomeState) -> Settled) {
        let counted = {
            let mut state = self.lock();
            if state.outcome.is_some() {
                return;
            }
            let outcome = decide(&mut state);
            let counts = state.unattended && !state.counted;
            if counts {
                state.counted = true;
            }
            state.outcome = Some(outcome.clone());
            counts.then_some(outcome)
        };
        if let Some(outcome) = counted {
            self.count(&outcome);
        }
        self.settled.send_replace(true);
    }

    fn count(&self, outcome: &Settled) {
        outcome.count(self.zid);
        #[cfg(all(test, feature = "db-tests"))]
        if let Some(counter) = outcome.counter() {
            tests::counted(&self.observation, counter);
        }
    }

    /// The request abandoned the vote: counted once, by the request.
    fn count_abandoned(&self) {
        first_contact_handed_back(FIRST_CONTACT_ABANDONED, self.zid, None);
        #[cfg(all(test, feature = "db-tests"))]
        tests::counted(&self.observation, "handed_back");
    }
}

/// The worker's side of a first vote's outcome: made with it, moved into the
/// task, the blocking work and, after a lost acknowledgement, the second
/// look's task. It writes the outcome once. Dropped without writing it (a
/// closure the pool never ran, an unwinding worker, a task or a look dropped
/// by a stopping runtime) it writes what can still be said: nothing written
/// when the worker never claimed its COMMIT, and unresolved when it did.
struct Settler {
    outcome: Option<Arc<FirstVoteOutcome>>,
}

impl Settler {
    fn new(outcome: &Arc<FirstVoteOutcome>) -> Self {
        Self {
            outcome: Some(outcome.clone()),
        }
    }

    /// Immediately before COMMIT: true when the worker may commit.
    fn claim(&self) -> bool {
        self.outcome
            .as_ref()
            .is_some_and(|outcome| outcome.commit())
    }

    fn settle(mut self, settled: Settled) {
        if let Some(outcome) = self.outcome.take() {
            outcome.write(|_| settled);
        }
    }
}

impl Drop for Settler {
    fn drop(&mut self) {
        if let Some(outcome) = self.outcome.take() {
            outcome.write(|state| {
                if state.claim == CLAIM_COMMITTING {
                    Settled::Unresolved {
                        transaction: None,
                        status: "worker_ended",
                    }
                } else {
                    state.claim = CLAIM_ABANDONED;
                    Settled::RolledBack("first_contact_unavailable")
                }
            });
        }
    }
}

/// The request's side of a first vote's outcome: dropped however the request
/// ends, it leaves counting to the worker's side, and counts an outcome that
/// arrived and was not taken.
struct Attending(Arc<FirstVoteOutcome>);

impl Drop for Attending {
    fn drop(&mut self) {
        let uncounted = {
            let mut state = self.0.lock();
            state.unattended = true;
            if state.counted {
                None
            } else {
                let outcome = state.outcome.clone();
                state.counted = outcome.is_some();
                outcome
            }
        };
        if let Some(outcome) = uncounted {
            self.0.count(&outcome);
        }
    }
}

/// A first contact's person and vote, committed together: the person's ids,
/// the code the token names, the vote's receipt, and the token once it is
/// signed.
#[derive(Clone)]
struct Committed {
    uid: Uid,
    pid: polis_auth::Pid,
    /// The conversation code the token names.
    code: String,
    vote: AcceptedVote,
    auth: Option<contract::Auth>,
}

/// Why the vote's statements, inside the first contact's transaction, roll
/// it back.
enum InTransaction {
    /// The person admission created is not this request's.
    NotThisRequest,
    /// One of the vote's own statements failed.
    Vote,
    /// The request abandoned the vote before the worker could claim its
    /// COMMIT (`FirstVoteOutcome`): the request has handed it back.
    Abandoned,
}

/// A first vote. The person and the vote are written in one transaction, in
/// a task the request does not own, so a request cancelled at any point
/// cannot stop work that may still commit; both exist or neither does. The
/// request answers from the worker's outcome (`FirstVoteOutcome`): until
/// `FIRST_CONTACT_WAIT`, the task's full reply for a commit, and the degraded
/// 200 from the person when that reply does not come. Once the worker has
/// claimed its COMMIT the write has begun: a COMMIT the second look cannot
/// tell about inside the reply window (`look_until`) is Node's error for a
/// failed write (500 `polis_err_vote`, `FAILED_WRITE`), never handed back;
/// one the database reports aborted stored nothing, and is handed back
/// marked, for Node to store once while Node exists; both are counted on
/// /health. A vote with nothing written, or one the request abandons before
/// the worker claims its COMMIT, is handed back marked too. Past the wait with no outcome, it hands the
/// vote back only if it abandons it before the claim; otherwise it waits for
/// the worker's outcome and answers from it.
#[allow(clippy::too_many_arguments)]
async fn serve_first_contact(
    req: &Request,
    res: Res,
    writer: &Writer,
    first: &FirstContact,
    new: NewParticipant,
    lane: Dispatch,
    admitted: Admitted,
    fields: ParsedFields,
    admission_started: tokio::time::Instant,
) -> Outgoing {
    let star = fields.starred.is_some();
    let subject = new.account.as_ref().map(|(_, subject)| subject.clone());
    #[cfg(all(test, feature = "db-tests"))]
    let observation = lane.active_dispatch.observation.clone();
    let outcome = FirstVoteOutcome::new(
        admitted.zid,
        #[cfg(all(test, feature = "db-tests"))]
        observation.clone(),
    );
    let _attending = Attending(outcome.clone());
    let wait_until = first_contact_wait_until(admission_started, tokio::time::Instant::now());
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    let _task = tokio::spawn(first_contact_vote(
        first.clone(),
        Some(first.looks.clone()),
        writer.admins.clone(),
        new,
        ExtendedInfo::of(req),
        lane,
        admitted,
        fields,
        Settler::new(&outcome),
        outcome.clone(),
        wait_until,
        done_tx,
    ));
    // A test drops the task itself, as a stopping runtime would.
    #[cfg(all(test, feature = "db-tests"))]
    if let Some(observation) = &observation {
        observation.lock().unwrap().task = Some(_task.abort_handle());
    }
    let wait = tokio::time::sleep_until(wait_until);
    tokio::pin!(wait);
    let mut task_ended = false;
    loop {
        match outcome.peek() {
            None => tokio::select! {
                served = &mut done_rx, if !task_ended => match served {
                    Ok((body,draw)) => {
                        outcome.take();
                        return accepted(req, res, body,draw);
                    }
                    Err(_) => task_ended = true,
                },
                () = outcome.settled() => {}
                () = &mut wait => break,
            },
            // A commit: the task's full reply, while it may still come.
            Some(Settled::Committed {
                confirmed: None, ..
            }) if !task_ended => tokio::select! {
                served = &mut done_rx => match served {
                    Ok((body,draw)) => {
                        outcome.take();
                        return accepted(req, res, body,draw);
                    }
                    Err(_) => task_ended = true,
                },
                () = &mut wait => break,
            },
            Some(_) => {
                return answer_first_vote(req, res, first, subject.as_deref(), star, &outcome)
                    .await;
            }
        }
    }
    #[cfg(all(test, feature = "db-tests"))]
    tests::hold_async(&observation, tests::Hold::AfterRequestWait).await;
    if outcome.abandon() == Abandon::Now {
        outcome.count_abandoned();
        return route::bad_gateway();
    }
    // The worker claimed its COMMIT, or has already written its outcome: only
    // that outcome answers, however long the worker takes to write it.
    outcome.settled().await;
    answer_first_vote(req, res, first, subject.as_deref(), star, &outcome).await
}

/// The request's answer from a first vote's outcome, which it takes, and
/// counts unless it is already counted: a commit is the degraded 200 with the
/// person's token (signed here when the task has not); a claimed COMMIT the
/// database reports aborted is the marked hand-back; anything else is
/// `not_written`: the marked hand-back when the worker never claimed its
/// COMMIT, Node's answer to a failed vote write when it did.
async fn answer_first_vote(
    req: &Request,
    res: Res,
    first: &FirstContact,
    subject: Option<&str>,
    star: bool,
    outcome: &FirstVoteOutcome,
) -> Outgoing {
    let Some((settled, counts)) = outcome.take() else {
        return not_written(req, res, outcome.committing());
    };
    if counts {
        outcome.count(&settled);
    }
    let person = match settled {
        Settled::Committed { person, .. } => person,
        // Claimed, and the database reports the COMMIT aborted: nothing was
        // stored, so the vote is handed back, marked, and Node stores it once
        // while Node exists. Counted as aborted above.
        Settled::RolledBack(FIRST_CONTACT_COMMIT_ABORTED) => return route::bad_gateway(),
        _ => return not_written(req, res, outcome.committing()),
    };
    let auth = match person.auth {
        Some(auth) => Some(auth),
        None => issue(first, person.uid, person.pid, &person.code, subject).await,
    };
    let mut body = degraded(person.pid.0 as i32, person.vote, star);
    body.auth = auth;
    accepted(req, res, body, None)
}

/// The answer to a first vote that was not stored, or whose COMMIT's outcome
/// cannot be told, other than a claimed COMMIT the database reports aborted
/// (`answer_first_vote` hands that back, counted as
/// `firstContactCommitAborted`). Before the worker claimed its COMMIT nothing
/// has begun: the vote is handed back, marked, and nginx gives it to Node.
/// Once the worker claimed it and the outcome cannot be told, the write is
/// never handed to Node (a hand-back then could store the person and the vote
/// twice): the answer is Node's to a vote it failed to write,
/// `handle_POST_votes`'s 500 `polis_err_vote`, unmarked, and the outcome is
/// counted on `/health` (`firstContactCommitUnresolved`,
/// `firstContactCommitUnknown`).
fn not_written(req: &Request, res: Res, claimed: bool) -> Outgoing {
    if claimed {
        route::fail_json(req, res, 500, Js::Str(FAILED_WRITE.into()))
    } else {
        route::bad_gateway()
    }
}

/// Node's code for a vote whose write failed (`server/src/routes/votes.ts`,
/// `handle_POST_votes`: anything but the named refusals is 500
/// `polis_err_vote`).
pub(crate) const FAILED_WRITE: &str = "polis_err_vote";

/// When a claimed first vote's answer is decided: the request's wait, then
/// the claimed COMMIT's protocol bound, then `SECOND_LOOK_BOUND`. After a
/// lost acknowledgement the second look keeps asking the database until
/// then. `writer_reply_bounds_tests` sums the same terms against nginx's
/// read timeout for the vote writer, with its margin.
pub(crate) fn look_until(wait_until: tokio::time::Instant) -> tokio::time::Instant {
    wait_until + first_contact_limits().connection_bounds().io + SECOND_LOOK_BOUND
}

/// A first contact from its one transaction to its reply, in a task the
/// request does not own. After the COMMIT, the referrer and origin, the token
/// and the follow-on (the star on the first contact's own connection, the
/// notification state, the next comment) run whether or not the request is
/// still there, each best effort: a failure among them degrades the reply,
/// never the vote. Any other outcome is the request's to answer and count;
/// the task only stays until it is written, as a stop waits for it.
#[allow(clippy::too_many_arguments)]
async fn first_contact_vote(
    lane: FirstContact,
    status_reads: Option<Arc<db::Pool>>,
    admins: Vec<i32>,
    new: NewParticipant,
    info: Option<ExtendedInfo>,
    dispatch: Dispatch,
    mut admitted: Admitted,
    fields: ParsedFields,
    settler: Settler,
    outcome: Arc<FirstVoteOutcome>,
    wait_until: tokio::time::Instant,
    done: tokio::sync::oneshot::Sender<(DurableSuccess, Option<Draw>)>,
) {
    #[cfg(all(test, feature = "db-tests"))]
    tests::inject(
        &dispatch.active_dispatch.observation,
        tests::Fault::BeforeCreate,
    );
    create(
        &lane,
        status_reads,
        look_until(wait_until),
        &admins,
        &admitted,
        new.account.as_ref().map(|(uid, _)| *uid).or(new.user),
        &fields,
        &dispatch.receipt,
        settler,
        #[cfg(all(test, feature = "db-tests"))]
        dispatch.active_dispatch.observation.clone(),
    )
    .await;
    let Some(person) = outcome.committed_unconfirmed() else {
        // Nothing written, a COMMIT whose outcome cannot be told, one the
        // second look confirmed, or a second look still running in its own
        // task.
        outcome.settled().await;
        return;
    };
    #[cfg(all(test, feature = "db-tests"))]
    tests::inject(
        &dispatch.active_dispatch.observation,
        tests::Fault::AfterCommit,
    );
    admitted.pid = person.pid.0 as i32;
    admitted.uid = person.uid.0;
    // Where the person came from, after the commit and not waited for, as
    // Node records it: on the notification lane, never on a pool the vote
    // uses.
    if let Some(info) = info {
        schedule_extended_info(&dispatch.background, admitted.zid, admitted.uid, info);
    }
    let subject = new.account.as_ref().map(|(_, subject)| subject.as_str());
    let auth = issue(&lane, person.uid, person.pid, &person.code, subject).await;
    outcome.set_auth(&auth);
    // The follow-on budget starts after the token, as a member's starts at
    // dispatch, and ends with the request's wait.
    let reply_deadline = (tokio::time::Instant::now() + DISPATCH_DEADLINE).min(wait_until);
    let (mut body, draw) = follow_on(
        lane.pool.clone(),
        None,
        dispatch.reads.clone(),
        dispatch.background.clone(),
        admitted,
        fields,
        person.vote,
        dispatch.env.clone(),
        dispatch.unit,
        reply_deadline,
        &dispatch.active_dispatch,
    )
    .await;
    body.auth = auth;
    #[cfg(all(test, feature = "db-tests"))]
    tests::inject(
        &dispatch.active_dispatch.observation,
        tests::Fault::AfterFollowOn,
    );
    let _ = done.send((body, draw));
}

fn degraded(pid: i32, vote: AcceptedVote, star: bool) -> DurableSuccess {
    DurableSuccess {
        next_comment: None,
        current_pid: pid,
        vote,
        follow_on: FollowOn {
            star: if star {
                FollowOnState::Degraded
            } else {
                FollowOnState::Absent
            },
            next_comment: FollowOnState::Degraded,
            notifications: NotificationState::BestEffort,
        },
        auth: None,
    }
}

/// A first contact's writes, on its own pool, in one transaction
/// (`polis_auth::admission::admit_then`): a user, the participant's extended
/// row and the participant under the participant-number lock, then the vote's
/// own statements (`append_in_transaction`), then COMMIT. Both are committed
/// or neither is. The blocking work owns the `settler` and writes the outcome
/// the moment `admit_then` returns (the vote in `receipt` too, for a commit),
/// so a failure after that point is never read as nothing written; a closure
/// the pool never runs, or one that unwinds, writes it as it is dropped. A
/// COMMIT whose acknowledgement was lost is handed to the second look, in a
/// task of its own on this runtime (`look_again`), which writes it.
///
/// The code is the one Node signs with: `getZinvite` takes the first row of
/// `select * from zinvites where zid = ($1);`, so for a conversation with more
/// than one code it is that row's, whichever code the request used. The same
/// query is read here, on this connection, before anything is written.
#[allow(clippy::too_many_arguments)]
async fn create(
    lane: &FirstContact,
    status_reads: Option<Arc<db::Pool>>,
    look_until: tokio::time::Instant,
    admins: &[i32],
    admitted: &Admitted,
    account: Option<Uid>,
    fields: &ParsedFields,
    receipt: &Arc<Mutex<Option<AcceptedVote>>>,
    settler: Settler,
    #[cfg(all(test, feature = "db-tests"))] observation: Option<tests::DispatchObservation>,
) {
    let admin_uids: Vec<Uid> = admins.iter().copied().map(Uid).collect();
    let zid = admitted.zid;
    let mut voter = admitted.clone();
    let fields = fields.clone();
    let receipt = receipt.clone();
    let runtime = tokio::runtime::Handle::current();
    #[cfg(all(test, feature = "db-tests"))]
    let pool = lane.pool.clone();
    // However it ends, the blocking work has written the outcome when this
    // returns, or handed it to the second look's task. Phase 1 reads `zinvites`
    // (pure read, zero writes) so a dead cached idle socket is discarded and
    // replaced once before `admit_then_claimed` ever runs.
    let _ = lane
        .pool
        .with_writer_prepared(
            None,
            move |c| {
                Ok(
                    c.query("select * from zinvites where zid = ($1);", &[&zid])?
                        .first()
                        .map(|row| row.try_get::<_, String>("zinvite"))
                        .transpose()?,
                )
            },
            move |c, code| {
                let settler = settler;
                let Some(code) = code else {
                    // The conversation has no code left to name: nothing written.
                    settler.settle(Settled::RolledBack("first_contact_no_code"));
                    return Ok(());
                };
                #[cfg(all(test, feature = "db-tests"))]
                for at in [
                    tests::Fault::InWorkerBeforeCommit,
                    tests::Fault::PauseBeforeCommit,
                ] {
                    tests::inject_in_creation(&observation, at, &pool);
                }
                // The person and vote the transaction returned, kept past a
                // COMMIT whose acknowledgement is lost, for the second look.
                let mut staged = None;
                #[cfg(all(test, feature = "db-tests"))]
                let mut lost = None;
                let outcome = join::admit_then_claimed(
                    c,
                    &join::Request {
                        zid: Zid(zid),
                        identity: account
                            .map_or(join::Identity::Anonymous, join::Identity::Account),
                        entry: join::Entry::Participation {
                            create_if_missing: true,
                        },
                        admin_uids: &admin_uids,
                        x_name: None,
                        x_email: None,
                        x_profile_image_url: None,
                    },
                    &FIRST_CONTACT_BOUNDS,
                    |tx, person| {
                        if !created_by_this_request(person, account) {
                            return Err(InTransaction::NotThisRequest);
                        }
                        #[cfg(all(test, feature = "db-tests"))]
                        tests::inject_in_creation(
                            &observation,
                            tests::Fault::PauseInTransaction,
                            &pool,
                        );
                        voter.pid = person.pid.0 as i32;
                        voter.uid = person.uid.0;
                        let vote = append_in_transaction(tx, &voter, &fields)
                            .map_err(|_| InTransaction::Vote)?;
                        #[cfg(all(test, feature = "db-tests"))]
                        if tests::loses_acknowledgement(&observation) {
                            lost = tx
                                .query_one("select txid_current()", &[])
                                .ok()
                                .map(|row| row.get::<_, i64>(0));
                        }
                        staged = Some(Committed {
                            uid: person.uid,
                            pid: person.pid,
                            code: code.clone(),
                            vote: vote.clone(),
                            auth: None,
                        });
                        Ok(vote)
                    },
                    |_| {
                        // The last thing before COMMIT, after the transaction id
                        // is read: the worker claims it, or rolls back because the
                        // request abandoned the vote. Once claimed, COMMIT is the
                        // only statement left, so the request's wait from here is
                        // one round trip and the second look.
                        if !settler.claim() {
                            return Err(InTransaction::Abandoned);
                        }
                        #[cfg(all(test, feature = "db-tests"))]
                        tests::hold(&observation, tests::Hold::AfterClaim);
                        Ok(())
                    },
                );
                #[cfg(all(test, feature = "db-tests"))]
                let outcome = tests::lose_acknowledgement(&observation, outcome, lost);
                let settled = match outcome {
                    Ok(join::Then::Created {
                        admitted: person,
                        value: vote,
                    }) => {
                        *receipt.lock().unwrap_or_else(|e| e.into_inner()) = Some(vote.clone());
                        Ok(Settled::Committed {
                            person: Committed {
                                uid: person.uid,
                                pid: person.pid,
                                code,
                                vote,
                                auth: None,
                            },
                            confirmed: None,
                        })
                    }
                    Err(join::ThenError::CommitUnknown { transaction }) => match staged {
                        Some(staged) => Err((transaction, staged)),
                        None => Ok(Settled::Unresolved {
                            transaction: Some(transaction),
                            status: "unstaged",
                        }),
                    },
                    // An existing participant: nothing was written.
                    Ok(join::Then::NotCreated(_)) => {
                        Ok(Settled::RolledBack("first_contact_not_created"))
                    }
                    Err(join::ThenError::Refused(_)) => {
                        Ok(Settled::RolledBack("first_contact_refused"))
                    }
                    // A lock wait past 100 ms, a statement past one second, the
                    // transaction past two, a dropped connection or one silent
                    // past `FIRST_CONTACT_SILENCE`: rolled back.
                    Err(join::ThenError::Unavailable) => {
                        Ok(Settled::RolledBack("first_contact_unavailable"))
                    }
                    Err(join::ThenError::Callback(InTransaction::NotThisRequest)) => {
                        Ok(Settled::RolledBack("first_contact_not_created"))
                    }
                    // The vote's own statements failed: the person rolled back
                    // with it.
                    Err(join::ThenError::Callback(InTransaction::Vote)) => {
                        Ok(Settled::RolledBack("first_contact_vote_refused"))
                    }
                    Err(join::ThenError::Callback(InTransaction::Abandoned)) => {
                        Ok(Settled::RolledBack(FIRST_CONTACT_ABANDONED))
                    }
                };
                match settled {
                    Ok(settled) => settler.settle(settled),
                    // The second look decides, in a task of its own: aborting the
                    // first contact's task does not stop it.
                    Err((transaction, staged)) => {
                        runtime.spawn(look_again(
                            settler,
                            status_reads,
                            look_until,
                            transaction,
                            staged,
                            receipt,
                            #[cfg(all(test, feature = "db-tests"))]
                            observation.clone(),
                        ));
                    }
                }
                #[cfg(all(test, feature = "db-tests"))]
                for at in [
                    tests::Fault::PauseAfterCommit,
                    tests::Fault::InWorkerAfterCommit,
                    tests::Fault::PoolErrorAfterCommit,
                ] {
                    tests::inject_in_creation(&observation, at, &pool);
                }
                Ok(())
            },
        )
        .await;
}

/// The second look at a COMMIT whose acknowledgement was lost, in a task of
/// its own: it asks the database until `until`, and writes what the
/// database says the transaction did. Dropped by a stopping runtime first,
/// its settler writes it unresolved.
#[allow(clippy::too_many_arguments)]
async fn look_again(
    settler: Settler,
    status_reads: Option<Arc<db::Pool>>,
    until: tokio::time::Instant,
    transaction: i64,
    staged: Committed,
    receipt: Arc<Mutex<Option<AcceptedVote>>>,
    #[cfg(all(test, feature = "db-tests"))] observation: Option<tests::DispatchObservation>,
) {
    // A test's look ends sooner (`tests::look_until`).
    #[cfg(all(test, feature = "db-tests"))]
    let until = tests::look_until(&observation).unwrap_or(until);
    let look = second_look(
        status_reads.as_ref(),
        transaction,
        until,
        #[cfg(all(test, feature = "db-tests"))]
        observation.clone(),
    )
    .await;
    #[cfg(all(test, feature = "db-tests"))]
    tests::hold_async(&observation, tests::Hold::BeforeLookSettles).await;
    settler.settle(match look {
        // Both exist: the reply is the one any failure after a commit gives,
        // from the ids the transaction returned.
        SecondLook::Committed => {
            *receipt.lock().unwrap_or_else(|e| e.into_inner()) = Some(staged.vote.clone());
            Settled::Committed {
                person: staged,
                confirmed: Some(transaction),
            }
        }
        SecondLook::Aborted => Settled::RolledBack(FIRST_CONTACT_COMMIT_ABORTED),
        SecondLook::Unresolved(status) => Settled::Unresolved {
            transaction: Some(transaction),
            status,
        },
    });
}

const FIRST_CONTACT_COMMIT_UNKNOWN: &str = "first_contact_commit_unknown";
/// The request's wait ran out before the worker claimed its COMMIT: the
/// request abandoned the vote, and the worker rolls back whenever it gets
/// there. Nothing was written, or ever will be.
const FIRST_CONTACT_ABANDONED: &str = "first_contact_abandoned";
/// A claimed COMMIT whose transaction the second look found aborted: nothing
/// was written, and the vote is handed back, marked, for Node to store once
/// while Node exists. Counted as `firstContactCommitAborted`.
const FIRST_CONTACT_COMMIT_ABORTED: &str = "first_contact_commit_aborted";

/// The least time the second look has: the bounds test counts it after the
/// claimed COMMIT's protocol bound. The look itself asks until `look_until`,
/// which is longer whenever the COMMIT failed before its bound.
pub(crate) const SECOND_LOOK_BOUND: Duration = Duration::from_millis(250);
/// The wait between two reads that could not tell.
const SECOND_LOOK_PAUSE: Duration = Duration::from_millis(50);

/// What the second look found of a transaction whose COMMIT acknowledgement
/// was lost.
pub(crate) enum SecondLook {
    Committed,
    Aborted,
    /// It cannot tell: still in progress, or every read failed (the pool
    /// full among them), when its time ran out; an id too old to answer
    /// for; or a status it does not know. One word of a closed set.
    Unresolved(&'static str),
}

/// Asks the database whether a first contact's transaction committed, after
/// its COMMIT's acknowledgement was lost: `SELECT txid_status($1)`, on a
/// connection of the first contact's look pool (`FirstContact::looks`,
/// `commit_look_limits`): never the first contact's write pool, whose
/// connection failed, and never an admission pool, so its asking never makes
/// a vote or a comment wait for a connection. While the answer is
/// "in progress", or a read fails, it asks again after `SECOND_LOOK_PAUSE`,
/// until `until`: the write has begun, so the writer keeps asking rather
/// than hand it to Node. Absence of the person's row would not prove
/// anything: the old session may still be finishing its COMMIT.
async fn second_look(
    pool: Option<&Arc<db::Pool>>,
    transaction: i64,
    until: tokio::time::Instant,
    #[cfg(all(test, feature = "db-tests"))] observation: Option<tests::DispatchObservation>,
) -> SecondLook {
    let Some(pool) = pool else {
        return SecondLook::Unresolved("unconfigured");
    };
    let look = async {
        loop {
            #[cfg(all(test, feature = "db-tests"))]
            let observation = observation.clone();
            let status = pool
                .with(move |c| {
                    #[cfg(all(test, feature = "db-tests"))]
                    if let Some(status) = tests::second_look_fault(&observation) {
                        return status;
                    }
                    Ok(c.query_one("SELECT txid_status($1)", &[&transaction])?
                        .try_get::<_, Option<String>>(0)?)
                })
                .await;
            let undecided = match status.as_ref().map(Option::as_deref) {
                Ok(Some("committed")) => return SecondLook::Committed,
                Ok(Some("aborted")) => return SecondLook::Aborted,
                Ok(Some("in progress")) => "in_progress",
                Ok(Some(_)) => return SecondLook::Unresolved("unrecognized"),
                Ok(None) => return SecondLook::Unresolved("unknown_transaction"),
                Err(_) => "read_failed",
            };
            if tokio::time::Instant::now() + SECOND_LOOK_PAUSE >= until {
                return SecondLook::Unresolved(undecided);
            }
            tokio::time::sleep(SECOND_LOOK_PAUSE).await;
        }
    };
    tokio::time::timeout_at(until, look)
        .await
        .unwrap_or(SecondLook::Unresolved("bound"))
}

/// The second look for another writer's first contact (the comment
/// writer's): the same reads, pauses and pool rule as a first vote's, asking
/// until `until` (`look_until` of the request's wait), with no test
/// observation.
pub(crate) async fn look_at_commit(
    pool: Option<&Arc<db::Pool>>,
    transaction: i64,
    until: tokio::time::Instant,
) -> SecondLook {
    second_look(
        pool,
        transaction,
        until,
        #[cfg(all(test, feature = "db-tests"))]
        None,
    )
    .await
}

/// A lost acknowledgement the second look found committed: answered with the
/// person's token and the vote's receipt. Every one is a line and a count
/// (`/health`), with the conversation and the transaction's id only.
fn first_contact_commit_confirmed(zid: i32, transaction: i64) {
    let count = FIRST_CONTACT_CONFIRMED.fetch_add(1, Ordering::Relaxed) + 1;
    eprintln!(
        "{{\"event\":\"post_votes_first_contact_commit_confirmed\",\"zid\":{zid},\"transaction\":{transaction},\"count\":{count}}}"
    );
}

/// A lost acknowledgement the second look could not resolve in the reply
/// window: answered with Node's error for a failed vote write, never handed
/// back (the person and the vote may exist). Every one is a line and a count
/// (`/health`), with the conversation, the transaction's id and what the
/// look found.
fn first_contact_commit_unresolved(zid: i32, transaction: i64, status: &'static str) {
    let count = FIRST_CONTACT_UNRESOLVED.fetch_add(1, Ordering::Relaxed) + 1;
    eprintln!(
        "{{\"event\":\"post_votes_first_contact_commit_unresolved\",\"zid\":{zid},\"transaction\":{transaction},\"status\":\"{status}\",\"count\":{count}}}"
    );
}

/// A claimed COMMIT the database reports aborted (refused at its end, or its
/// session ended): nothing was written, neither the person nor the vote, so
/// the request is handed back to Node (the 502 marked
/// `X-Polis-Vote-Dispatch: not-started`), which stores it once. A line and a
/// count (`/health`); the route counts the answer as `handedBack`.
fn first_contact_commit_aborted(zid: i32) {
    let count = FIRST_CONTACT_ABORTED.fetch_add(1, Ordering::Relaxed) + 1;
    eprintln!(
        "{{\"event\":\"post_votes_first_contact_commit_aborted\",\"zid\":{zid},\"count\":{count}}}"
    );
}

/// Whether an admission's person is this first contact's: a new anonymous
/// user and its participant, or, for an account, a new participant of that
/// user.
pub(crate) fn created_by_this_request(admitted: &join::Admitted, account: Option<Uid>) -> bool {
    admitted.new_participant
        && match account {
            None => admitted.new_user,
            Some(uid) => !admitted.new_user && admitted.uid == uid,
        }
}

/// Where a person came from, as Node's participant middleware records it
/// when it creates a participant (`addParticipantAndMetadata`): the `Referer`
/// header (or `Referrer` when that is absent or empty) up to its first `?` or
/// `#`, and the `Origin` header, each only when the request carries it
/// non-empty. Neither is truncated to its column. Node's encrypted address,
/// written only by a deployment named `PolisWebServer`, is not written here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtendedInfo {
    referrer: Option<String>,
    origin: Option<String>,
}

impl ExtendedInfo {
    /// None when the request carries neither: Node then writes nothing.
    pub(crate) fn of(req: &Request) -> Option<Self> {
        let header = |name| req.headers.get(name).filter(|value| !value.is_empty());
        let referrer = header("referer")
            .or_else(|| header("referrer"))
            .map(|referrer| {
                referrer
                    .split(['?', '#'])
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            });
        let origin = header("origin").map(str::to_owned);
        (referrer.is_some() || origin.is_some()).then_some(Self { referrer, origin })
    }
}

/// Writes `info` to the extended row of the participant just created, best
/// effort and not waited for, as Node does: on the notification lane, whose
/// admission bound and pool no vote waits on. One statement, so a value longer
/// than its column fails it and nothing is written, as in Node. Not admitted
/// (the lane full) or failed, it is counted and logged with the count only;
/// the values never reach a line.
///
/// A referrer and an origin are personal data, and they are sent only where
/// the server's log cannot write them: the external id's rule
/// (`external_id_may_be_sent`), read on the connection that would send them,
/// just before, for each write, so a setting changed after startup is seen.
/// Settings that are unsafe or cannot be read: nothing is sent, and the write
/// is counted as dropped and logged with its reason and a count.
fn schedule_extended_info(
    lane: &Arc<NotificationPool>,
    zid: i32,
    uid: i32,
    info: ExtendedInfo,
) -> bool {
    // Node stamps the row with its own clock when it sends the update.
    let modified = crate::clock::now_ms() as i64;
    lane.schedule_reporting(
        move |c| {
            write_extended_info(
                c,
                zid,
                uid,
                &info,
                modified,
                "post_votes_first_contact_extended_info_not_sent",
            )
        },
        NotificationPool::record_extended_info_drop,
    )
}

/// The referrer and origin a first contact records on its participant's
/// extended row, on the connection that sends them: the vote writer's and the
/// comment writer's alike. `event` names the line a refusal to send is
/// counted under.
pub(crate) fn write_extended_info(
    c: &mut Client,
    zid: i32,
    uid: i32,
    info: &ExtendedInfo,
    modified: i64,
    event: &str,
) -> Result<()> {
    if !external_id_may_be_sent(c) {
        let count = EXTENDED_INFO_NOT_SENT.fetch_add(1, Ordering::Relaxed) + 1;
        if count.is_power_of_two() {
            eprintln!(
                "{{\"event\":\"{event}\",\"reason\":\"{EXTERNAL_ID_LOGGING}\",\"count\":{count}}}"
            );
        }
        anyhow::bail!("{EXTERNAL_ID_LOGGING}");
    }
    c.execute(
        "update participants_extended
                 set referrer=coalesce($3,referrer), origin=coalesce($4,origin), modified=$5
                 where zid=$1 and uid=$2",
        &[&zid, &uid, &info.referrer, &info.origin, &modified],
    )?;
    Ok(())
}

/// A first contact handed back. A commit whose outcome is unknown with no
/// transaction id to look at (the request's wait ran out) may have created a
/// participant and its vote that Node, given the request, creates again:
/// every one is a line and a count (`/health`), never silent.
fn first_contact_handed_back(reason: &'static str, zid: i32, transaction: Option<i64>) {
    if reason == FIRST_CONTACT_COMMIT_UNKNOWN {
        let count = FIRST_CONTACT_UNKNOWN.fetch_add(1, Ordering::Relaxed) + 1;
        let transaction = transaction.map_or_else(|| "null".to_owned(), |id| id.to_string());
        eprintln!(
            "{{\"event\":\"post_votes_first_contact_commit_unknown\",\"zid\":{zid},\"transaction\":{transaction},\"count\":{count}}}"
        );
    } else {
        let count = FIRST_CONTACT_HANDED_BACK.fetch_add(1, Ordering::Relaxed) + 1;
        if count.is_power_of_two() {
            eprintln!(
                "{{\"event\":\"post_votes_first_contact_handed_back\",\"reason\":\"{reason}\",\"count\":{count}}}"
            );
        }
    }
}

/// The token for a participant this request created, signed after the
/// commit, off the async runtime, as Node issues it: anonymous for a new
/// user, a standard user's (its subject from the token it presented) for an
/// account.
pub(crate) async fn issue(
    lane: &FirstContact,
    uid: Uid,
    pid: polis_auth::Pid,
    code: &str,
    subject: Option<&str>,
) -> Option<contract::Auth> {
    let keys = lane.keys.clone();
    let (issuer, audience, cid) = (lane.issuer.clone(), lane.audience.clone(), code.to_owned());
    let subject = subject.map(str::to_owned);
    let token = tokio::task::spawn_blocking(move || {
        let identity = match subject.as_deref() {
            None => polis_auth::participant_mint::Identity::anonymous(uid),
            Some(subject) => polis_auth::participant_mint::Identity::standard_user(uid, subject)?,
        };
        polis_auth::participant_mint::mint(&keys, identity, &cid, pid, &issuer, &audience, || {
            (crate::clock::now_ms() / 1000.0) as u64
        })
    })
    .await;
    match token {
        Ok(Ok(token)) => Some(contract::Auth {
            token,
            token_type: "Bearer".into(),
            // Node's one year (ensure-participant.ts, the token's lifetime).
            expires_in: 31_536_000,
        }),
        _ => {
            eprintln!("{{\"event\":\"post_votes_first_contact_token_unavailable\"}}");
            None
        }
    }
}

fn accepted(req: &Request, res: Res, body: DurableSuccess, draw: Option<Draw>) -> Outgoing {
    // A fixed receipt of integers/bool is always serializable. Even a future
    // optional-body codec error must retain this receipt with HTTP 200.
    let fallback = format!(
        "{{\"currentPid\":{},\"vote\":{{\"tid\":{},\"vote\":{},\"created\":{},\"replayed\":{}}},\"followOn\":{{\"star\":\"{}\",\"nextComment\":\"degraded\",\"notifications\":\"best_effort\"}}}}",
        body.current_pid,
        body.vote.tid,
        body.vote.vote,
        body.vote.created,
        body.vote.replayed,
        if body.follow_on.star == FollowOnState::Absent {
            "absent"
        } else {
            "degraded"
        }
    );
    let encoded = serde_json::to_string(&body);
    if encoded.is_err()
        || body.follow_on.star == FollowOnState::Degraded
        || body.follow_on.next_comment == FollowOnState::Degraded
        || body.follow_on.notifications == NotificationState::Degraded
    {
        let count = DEGRADED.fetch_add(1, Ordering::Relaxed) + 1;
        if count.is_power_of_two() {
            eprintln!(
                "{{\"event\":\"post_votes_durable_accepted_with_degraded_follow_on\",\"count\":{count}}}"
            );
        }
    }
    let delivered = encoded.is_ok() && body.next_comment.is_some();
    let response = route::json_text(req, res, 200, encoded.unwrap_or(fallback));
    if delivered {
        replies::POST.record(draw);
    }
    response
}

#[cfg(all(test, feature = "db-tests"))]
#[allow(clippy::too_many_arguments)]
async fn dispatch(
    pool: Arc<db::Pool>,
    reads: Arc<db::Pool>,
    background: Arc<NotificationPool>,
    admitted: Admitted,
    fields: ParsedFields,
    env: String,
    unit: f64,
    receipt: Arc<Mutex<Option<AcceptedVote>>>,
    reply_deadline: tokio::time::Instant,
    active_dispatch: ActiveDispatch,
    plan: VotePlan,
) -> Result<Outcome> {
    dispatch_reply(
        pool,
        reads,
        background,
        admitted,
        fields,
        env,
        unit,
        receipt,
        reply_deadline,
        active_dispatch,
        plan,
    )
    .await
    .map(|(outcome, _)| outcome)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_reply(
    pool: Arc<db::Pool>,
    reads: Arc<db::Pool>,
    background: Arc<NotificationPool>,
    admitted: Admitted,
    fields: ParsedFields,
    env: String,
    unit: f64,
    receipt: Arc<Mutex<Option<AcceptedVote>>>,
    reply_deadline: tokio::time::Instant,
    active_dispatch: ActiveDispatch,
    plan: VotePlan,
) -> Result<(Outcome, Option<Draw>)> {
    let alarm_after = DISPATCH_ACQUIRE_ALARM;
    #[cfg(all(test, feature = "db-tests"))]
    let observation = active_dispatch.observation.clone();
    #[cfg(all(test, feature = "db-tests"))]
    let alarm_after = observation
        .as_ref()
        .and_then(|o| o.lock().unwrap().acquire_alarm_after)
        .unwrap_or(alarm_after);
    let (zid, tid) = (admitted.zid, fields.tid);
    let alarm = move || {
        ACQUIRE_ALARM_HITS.fetch_add(1, Ordering::Relaxed);
        eprintln!(
            "{{\"event\":\"post_votes_writer_acquire_alarm\",\"alarmMs\":{},\"zid\":{zid},\"tid\":{tid}}}",
            alarm_after.as_millis()
        );
        #[cfg(all(test, feature = "db-tests"))]
        if let Some(observation) = &observation {
            observation.lock().unwrap().acquire_alarms += 1;
        }
    };
    let created = match plan.append(&pool, &admitted, &fields, (alarm_after, alarm)).await
        .inspect_err(|error| {
            if let Some(timeout) = error.downcast_ref::<db::DispatchedAcquireTimeout>() {
                eprintln!(
                    "{{\"event\":\"post_votes_writer_acquire_cutoff\",\"zid\":{zid},\"tid\":{tid},\"wait_ms\":{}}}",
                    timeout.waited.as_millis()
                );
            }
        })? {
        Attempt::Stored(created) => created,
        Attempt::Failed(outcome) => return Ok((outcome,None)),
        Attempt::Locked => return Ok((Outcome::Failure(500, FAILED_WRITE),None)),
    };
    *receipt.lock().unwrap_or_else(|e| e.into_inner()) = Some(created.clone());
    let fallback = degraded(admitted.pid, created.clone(), fields.starred.is_some());
    let reply_deadline = if plan.waiting.load(Ordering::Acquire) {
        plan.ingress + wait::VOTE_REPLY
    } else {
        reply_deadline
    };
    let follow = follow_on(
        pool,
        Some(&plan.slots),
        reads,
        background,
        admitted,
        fields,
        created,
        env,
        unit,
        reply_deadline,
        &active_dispatch,
    );
    let (body, draw) = tokio::time::timeout_at(plan.ingress + wait::VOTE_REPLY, follow)
        .await
        .unwrap_or((fallback, None));
    Ok((Outcome::Success(body), draw))
}

/// What follows a durable vote, all best effort, each failure degrading only
/// its own part of the reply: the notification state on the notification
/// lane, the star (on `star_pool`: the append pool for a member, the first
/// contact's own pool for a first vote), and the next comment on the
/// follow-on lane and the reads pool.
#[allow(clippy::too_many_arguments)]
async fn follow_on(
    star_pool: Arc<db::Pool>,
    slots: Option<&VoteSlots>,
    reads: Arc<db::Pool>,
    background: Arc<NotificationPool>,
    admitted: Admitted,
    fields: ParsedFields,
    created: AcceptedVote,
    env: String,
    unit: f64,
    reply_deadline: tokio::time::Instant,
    _active_dispatch: &ActiveDispatch,
) -> (DurableSuccess, Option<Draw>) {
    let mut draw = None;
    let notified = schedule_notification(background.clone(), admitted.clone());
    #[cfg(all(test, feature = "db-tests"))]
    if let Some(observation) = &_active_dispatch.observation {
        observation.lock().unwrap().notification_scheduled = notified;
    }
    let mut body = degraded(admitted.pid, created.clone(), fields.starred.is_some());
    if !notified {
        body.follow_on.notifications = NotificationState::Degraded;
    }
    let lang = fields.lang.clone();
    if fields.starred.is_some() {
        let a = admitted.clone();
        // Optional work must never take the connection reserved for a
        // lock wait. Keep the permit through the blocking call even if
        // the response deadline drops the awaiting future.
        let permit = match slots {
            Some(slots) => match slots.fast.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => return (body, None),
            },
            None => None,
        };
        if star_pool
            .with(move |c| {
                let _permit = permit;
                star(c, &a, &fields, created.created)
            })
            .await
            .is_err()
        {
            return (body, None);
        }
        body.follow_on.star = FollowOnState::Complete;
    }
    let a = admitted.clone();
    // Waiting is post-receipt: it owns no database connection and can outlive
    // the unchanged HTTP deadline. At most one follow-on enters the reads
    // pool, leaving the other existing slot for admission.
    let Ok(permits) = admitted.follow_on.acquire_until(reply_deadline).await else {
        return (body, None);
    };
    #[cfg(all(test, feature = "db-tests"))]
    let selection_observation = _active_dispatch.observation.clone();
    let selection_started = tokio::time::Instant::now();
    if let Ok(completed) = reads
        .with_acquire_alarm(
            DISPATCH_ACQUIRE_ALARM,
            || eprintln!("{{\"event\":\"post_votes_follow_on_acquire_alarm\"}}"),
            move |c| {
                // Keep both capacity limits until the blocking work ends,
                // including when its awaiting future has been dropped.
                let _permits = permits;
                if !a.follow_on.can_finish(reply_deadline) {
                    // Too little time remains for a full selection, or the
                    // reply has already gone. Keep exhaustion analytics without
                    // spending the lane on a row unlikely to reach the caller.
                    Ok((None, exhausted(c, &a)?))
                } else {
                    #[cfg(all(test, feature = "db-tests"))]
                    if let Some(observation) = selection_observation {
                        observation.lock().unwrap().selection_started = true;
                    }
                    let completed = complete_reply(c, &a, &env, unit, lang.as_deref());
                    // Include acquiring the reads connection and blocking-task
                    // scheduling, not just SQL, in the next duration estimate.
                    a.follow_on.record_selection(selection_started.elapsed());
                    let completed = completed?;
                    let exhausted = completed.0.next_comment.is_none();
                    Ok((Some(completed), exhausted))
                }
            },
        )
        .await
    {
        let (completed, exhausted) = completed;
        if let Some((completed, outcome)) = completed {
            draw = outcome;
            body.next_comment = completed.next_comment;
            body.follow_on.next_comment = if body.next_comment.is_some() {
                FollowOnState::Complete
            } else {
                FollowOnState::Absent
            };
        }
        if exhausted
            && !background.schedule(move |c| {
                c.execute(
                    "insert into event_ptpt_no_more_comments(zid,pid,votes_placed)
                values($1,$2,(select count(*) from votes where zid=$1 and pid=$2))",
                    &[&admitted.zid, &admitted.pid],
                )?;
                Ok(())
            })
        {
            body.follow_on.notifications = NotificationState::Degraded;
        }
    }
    (body, draw)
}

// Bound retained post-receipt work independently of vote admission. Overflow
// or wait expiry degrades only this optional work, never the durable receipt.
// The reads pool separately bounds dispatched acquisition at five seconds;
// neither wait holds a connection. SQL and HTTP deadlines stay unchanged.
const FOLLOW_ON_MAX_PENDING: usize = 64;
const FOLLOW_ON_WAIT: Duration = Duration::from_secs(30);
#[derive(Debug)]
struct FollowOnLane {
    pending: Arc<tokio::sync::Semaphore>,
    running: Arc<tokio::sync::Semaphore>,
    waiting: Mutex<std::collections::BTreeSet<(tokio::time::Instant, u64)>>,
    selection: Mutex<Option<(tokio::time::Instant, Duration)>>,
    sequence: AtomicU64,
    changed: tokio::sync::Notify,
}
impl Default for FollowOnLane {
    fn default() -> Self {
        Self {
            pending: Arc::new(tokio::sync::Semaphore::new(FOLLOW_ON_MAX_PENDING)),
            running: Arc::new(tokio::sync::Semaphore::new(1)),
            waiting: Mutex::default(),
            selection: Mutex::default(),
            sequence: AtomicU64::new(0),
            changed: tokio::sync::Notify::new(),
        }
    }
}
// Cancellation, wait expiry and blocking completion all release capacity and
// wake waiting tasks. The queue lock is held only to choose/remove an entry,
// never while waiting, querying PostgreSQL or selecting a comment.
#[derive(Debug)]
struct FollowOnSlot {
    lane: Arc<FollowOnLane>,
    key: (tokio::time::Instant, u64),
    _pending: tokio::sync::OwnedSemaphorePermit,
    running: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Drop for FollowOnSlot {
    fn drop(&mut self) {
        self.lane
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        drop(self.running.take());
        self.lane.changed.notify_waiters();
    }
}
impl FollowOnLane {
    fn can_finish(&self, deadline: tokio::time::Instant) -> bool {
        let now = tokio::time::Instant::now();
        let selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        // A short-lived estimate recovers after a host pause or a change of
        // conversation size. Without a recent sample, attempt live work.
        let estimate = selection
            .filter(|(at, _)| now.duration_since(*at) < DISPATCH_DEADLINE)
            .map_or(Duration::ZERO, |(_, duration)| duration);
        deadline.saturating_duration_since(now) > estimate
    }

    fn record_selection(&self, elapsed: Duration) {
        let now = tokio::time::Instant::now();
        let mut selection = self.selection.lock().unwrap_or_else(|e| e.into_inner());
        // A recent selection plus 25% headroom reserves time for returning the
        // result. This is a prediction, never an extension of the reply budget.
        *selection = Some((now, elapsed.saturating_add(elapsed / 4)));
    }

    #[cfg(all(test, feature = "db-tests"))]
    async fn acquire(self: &Arc<Self>) -> Result<FollowOnSlot> {
        self.acquire_until(tokio::time::Instant::now() + DISPATCH_DEADLINE)
            .await
    }

    async fn acquire_until(
        self: &Arc<Self>,
        deadline: tokio::time::Instant,
    ) -> Result<FollowOnSlot> {
        let pending = self
            .pending
            .clone()
            .try_acquire_owned()
            .context("follow-on queue full")?;
        let key = (deadline, self.sequence.fetch_add(1, Ordering::Relaxed));
        let mut slot = FollowOnSlot {
            lane: self.clone(),
            key,
            _pending: pending,
            running: None,
        };
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key);
        tokio::time::timeout(FOLLOW_ON_WAIT, async {
            loop {
                // Register before testing the queue so a completion cannot be
                // missed between checking capacity and waiting for it.
                let notified = self.changed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                {
                    let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
                    // Earliest reply deadline first. Entries with insufficient
                    // time run only the exhaustion check in the blocking task;
                    // they cannot consume a full selection ahead of live work.
                    if waiting.first().copied() == Some(key)
                        && let Ok(running) = self.running.clone().try_acquire_owned()
                    {
                        waiting.remove(&key);
                        slot.running = Some(running);
                        return;
                    }
                }
                // Deadline order never changes as time passes. Removal and
                // completion notify all waiters; no expiry timer is needed.
                notified.await;
            }
        })
        .await
        .context("follow-on wait expired")?;
        Ok(slot)
    }
}

/// A separate admission bound covers both active work and tasks waiting for
/// the two database connections. Admission never waits or spawns on overflow.
struct NotificationPool {
    pool: Arc<db::Pool>,
    admitted: Arc<tokio::sync::Semaphore>,
    dropped: std::sync::atomic::AtomicU64,
    /// A first contact's extended-row writes not admitted or failed
    /// (`schedule_extended_info`).
    extended_info_dropped: std::sync::atomic::AtomicU64,
}

impl NotificationPool {
    fn new(pool: Arc<db::Pool>) -> Arc<Self> {
        Arc::new(Self {
            pool,
            admitted: Arc::new(tokio::sync::Semaphore::new(64)),
            dropped: std::sync::atomic::AtomicU64::new(0),
            extended_info_dropped: std::sync::atomic::AtomicU64::new(0),
        })
    }

    fn schedule<F>(self: &Arc<Self>, work: F) -> bool
    where
        F: FnOnce(&mut Client) -> Result<()> + Send + 'static,
    {
        self.schedule_reporting(work, Self::record_drop)
    }

    /// `schedule`, with the counter a drop is reported to.
    fn schedule_reporting<F>(self: &Arc<Self>, work: F, dropped: fn(&Self)) -> bool
    where
        F: FnOnce(&mut Client) -> Result<()> + Send + 'static,
    {
        let Ok(permit) = self.admitted.clone().try_acquire_owned() else {
            dropped(self);
            return false;
        };
        let lane = self.clone();
        tokio::spawn(async move {
            // Keep admission through the actual blocking operation, even if
            // its awaiting future is dropped. A pool timeout drops the closure
            // and its permit without ever running the work.
            let result = lane
                .pool
                .with(move |c| {
                    let _permit = permit;
                    work(c)
                })
                .await;
            if result.is_err() {
                dropped(&lane);
            }
        });
        true
    }

    fn record_extended_info_drop(&self) {
        let dropped = self.extended_info_dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if dropped.is_power_of_two() {
            eprintln!(
                "{{\"event\":\"post_votes_first_contact_extended_info_dropped\",\"count\":{dropped}}}"
            );
        }
    }

    fn record_drop(&self) {
        let dropped = self
            .dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        // Report exponentially so overload cannot create an unbounded log stream.
        if dropped.is_power_of_two() {
            eprintln!("{{\"event\":\"vote_notification_dropped\",\"count\":{dropped}}}");
        }
    }
}

fn schedule_notification(pool: Arc<NotificationPool>, admitted: Admitted) -> bool {
    // Best effort: capacity, acquisition, lock/statement failures and shutdown
    // may drop work. No durable queue, retry or flush guarantee. Later votes
    // may refresh state but cannot repair every missed suppression decision.
    pool.schedule(move |c| notification_state(c, &admitted))
}

static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
struct ActiveDispatch {
    _dispatched: crate::shutdown::Dispatched,
    #[cfg(all(test, feature = "db-tests"))]
    observation: Option<tests::DispatchObservation>,
}
impl ActiveDispatch {
    /// None once the process is stopping: the vote is not dispatched.
    fn begin() -> Option<Self> {
        let dispatched = crate::shutdown::Dispatched::begin()?;
        IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        Some(Self {
            _dispatched: dispatched,
            #[cfg(all(test, feature = "db-tests"))]
            observation: tests::current_dispatch_observation(),
        })
    }

    /// A dispatch in a test process, which never stops.
    #[cfg(all(test, feature = "db-tests"))]
    fn new() -> Self {
        Self::begin().expect("a test process is never stopping")
    }
}
impl Drop for ActiveDispatch {
    fn drop(&mut self) {
        #[cfg(all(test, feature = "db-tests"))]
        if let Some(observation) = &self.observation {
            observation.lock().unwrap().finished = true;
        }
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}
static SERVED: AtomicU64 = AtomicU64::new(0);
static HANDED_BACK: AtomicU64 = AtomicU64::new(0);
/// Of `HANDED_BACK`, the votes whose conversation the live writer's list does
/// not name (`UNLISTED`).
static UNLISTED_HANDED_BACK: AtomicU64 = AtomicU64::new(0);
static DEGRADED: AtomicU64 = AtomicU64::new(0);
static UNKNOWN: AtomicU64 = AtomicU64::new(0);
static ACQUIRE_ALARM_HITS: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_UNKNOWN: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_HANDED_BACK: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_CONFIRMED: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_UNRESOLVED: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_ABORTED: AtomicU64 = AtomicU64::new(0);
/// Extended-row writes not sent for the server's logging settings; each is
/// also counted in `firstContactExtendedInfoDropped`.
static EXTENDED_INFO_NOT_SENT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn observe(out: &Outgoing, handback: Option<&str>) {
    let (counter, event) = if out.status == 502 {
        (&HANDED_BACK, "post_votes_handed_back")
    } else {
        (&SERVED, "post_votes_served")
    };
    let count = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if out.status == 502 && handback == Some(UNLISTED) {
        UNLISTED_HANDED_BACK.fetch_add(1, Ordering::Relaxed);
    }
    if count.is_power_of_two() {
        eprintln!("{{\"event\":\"{event}\",\"count\":{count}}}");
    }
    if out.status == 202 {
        UNKNOWN.fetch_add(1, Ordering::Relaxed);
    }
}

/// Notification work the live writer has queued and not finished: what
/// `/health` reports and what a stop waits for.
pub(crate) fn notifications_in_flight(app: &App) -> usize {
    app.post_votes
        .as_ref()
        .map_or(0, |w| 64 - w.background.admitted.available_permits())
}

pub(crate) fn health(app: &App) -> Js {
    let mut body = js::Obj::new();
    // Enabled means serving participants: the live writer only.
    body.set("enabled", Js::Bool(app.post_votes.is_some()));
    body.set(
        "mode",
        Js::Str(
            if app.post_votes.is_some() {
                "live"
            } else if app.post_votes_observe.is_some() {
                "observe"
            } else {
                "off"
            }
            .into(),
        ),
    );
    // Only with the wait switch on: off, the body is unchanged.
    if app.post_votes.as_ref().is_some_and(|w| w.wait) {
        body.set("wait", Js::Bool(true));
    }
    // Only with the live writer: the switches it was started with, its
    // conversation list's mode and count (never a code), whether its startup
    // check passed, and the votes handed back because their conversation is
    // not listed (counted in `handedBack` too). Off or in observe mode, the
    // body is unchanged. The deploy check compares these with the box's
    // settings.
    if let Some(writer) = &app.post_votes {
        let mut switches = js::Obj::new();
        switches.set("identityNoWrite", Js::Bool(writer.identity_no_write));
        switches.set("firstContact", Js::Bool(writer.first_contact.is_some()));
        switches.set("wait", Js::Bool(writer.wait));
        body.set("switches", Js::Obj(switches));
        body.set(
            "handBackTopicSelections",
            Js::Bool(writer.hand_back_topic_selections),
        );
        body.set("conversations", writer.conversations.health());
        if let Some(scores) = &app.post_votes_stored_weights
            && scores.is_stored_weights()
        {
            body.set("storedWeights", replies::POST.health(scores));
        }
        body.set(
            "startupCheck",
            Js::Str(
                if write_check::PASSED.load(Ordering::Relaxed) {
                    "passed"
                } else {
                    "not run"
                }
                .into(),
            ),
        );
        body.set(
            "handedBackUnlisted",
            Js::Num(UNLISTED_HANDED_BACK.load(Ordering::Relaxed) as f64),
        );
        classify::write_health(&mut body);
    }
    for (key, value) in [
        ("served", &SERVED),
        ("handedBack", &HANDED_BACK),
        ("durableAcceptedWithDegradedFollowOn", &DEGRADED),
        ("unknown", &UNKNOWN),
        ("writerAcquireAlarmHits", &ACQUIRE_ALARM_HITS),
        ("inFlight", &IN_FLIGHT),
    ] {
        body.set(key, Js::Num(value.load(Ordering::Relaxed) as f64));
    }
    // Only with the first-contact switch on: off, the body is unchanged.
    if let Some(writer) = app
        .post_votes
        .as_ref()
        .filter(|w| w.first_contact.is_some())
    {
        for (key, value) in [
            ("firstContactHandedBack", &FIRST_CONTACT_HANDED_BACK),
            ("firstContactCommitUnknown", &FIRST_CONTACT_UNKNOWN),
            ("firstContactCommitConfirmed", &FIRST_CONTACT_CONFIRMED),
            ("firstContactCommitUnresolved", &FIRST_CONTACT_UNRESOLVED),
            ("firstContactCommitAborted", &FIRST_CONTACT_ABORTED),
            (
                "firstContactExtendedInfoDropped",
                &writer.background.extended_info_dropped,
            ),
        ] {
            body.set(key, Js::Num(value.load(Ordering::Relaxed) as f64));
        }
    }
    body.set(
        "notificationsInFlight",
        Js::Num(notifications_in_flight(app) as f64),
    );
    body.set(
        "notificationDropped",
        Js::Num(
            app.post_votes
                .as_ref()
                .map_or(0, |w| w.background.dropped.load(Ordering::Relaxed)) as f64,
        ),
    );
    Js::Obj(body)
}

/// Why the route prelude answered a vote without reaching `handle`, in the
/// prelude's own order (`route::serve`): the revocation snapshot, the
/// writer's eligibility, the HTTPS rule and the body checks. The prelude
/// refuses no request for its origin, so there is no origin reason. Pure: no
/// database work. Observe mode records it when the record has no reason.
pub(crate) fn shape_reason(app: &App, req: &Request) -> Option<&'static str> {
    if let Some(raw) = req.headers.get("authorization")
        && crate::revocation::refusal(app, raw, (crate::clock::now_ms() / 1000.0) as u64).is_some()
    {
        return Some("revoked");
    }
    if app.post_votes.is_none() && app.post_votes_observe.is_none() {
        return Some("unconfigured");
    }
    if !app.production {
        return Some("not_production");
    }
    if let Err(reason) = request_reasoned(req) {
        return Some(reason);
    }
    if !(app.dev_mode
        || app.use_network_host
        || req.headers.get("x-forwarded-proto") == Some("https"))
    {
        return Some("not_https");
    }
    let has_body = req.headers.get("transfer-encoding").is_some()
        || req
            .headers
            .get("content-length")
            .is_some_and(|v| !js::string_to_number(v).is_nan());
    if has_body
        && !crate::params::body_is_modelled(
            req.headers.get("content-type"),
            req.headers.get("content-encoding"),
        )
    {
        return Some("body_unmodelled");
    }
    if matches!(
        crate::params::parse_body(req.headers.get("content-type"), has_body, &req.body),
        crate::params::Body::Invalid
    ) {
        return Some("parameter");
    }
    None
}

/// What a copy says about itself without any database work: whether it
/// carries a star and a language. Never the statement, the vote, the token or
/// the conversation code.
pub(crate) fn copy_facts(req: &Request) -> (bool, bool) {
    let Ok((_, raw)) = request_reasoned(req) else {
        return (false, false);
    };
    let present = |v: &Option<serde_json::Value>| v.as_ref().is_some_and(|v| !v.is_null());
    (present(&raw.starred), present(&raw.lang))
}

/// A future gateway can distinguish explicit pre-dispatch hand-back from its
/// own transport 502. Never emit this marker for a vote that may be stored: a
/// first vote whose worker claimed its COMMIT is answered by Rust
/// (`not_written`) unless the database reports that COMMIT aborted, when
/// nothing was stored and the vote is handed back (`answer_first_vote`).
pub(crate) fn mark_handback(out: &mut Outgoing) {
    out.headers
        .push(("X-Polis-Vote-Dispatch".into(), "not-started".into()));
}
