//! POST /api/v3/comments for an existing member of a conversation: an
//! ordinary comment and, when the request carries one, its author's vote.
//!
//! Switched off unless `POLIS_API_POST_COMMENTS` is set, and a conversation
//! is listed in `POLIS_API_POST_COMMENTS_CONVERSATIONS`. Requests outside
//! this model go back to Node (502) before anything is written, with a named reason. The comment
//! and its author's vote are one transaction. Once it is dispatched a failure
//! is a hand-back only when PostgreSQL itself refused a statement of it
//! before any commit was asked for, which proves nothing is stored
//! (`refusal`, `vote_refusal`): Node must never be asked to repeat a comment
//! that may already be stored.
//!
//! The handler shares nothing with votes or the next comment: its three pools
//! (admission reads, the insert, notification work) are its own, it takes no
//! lock but the comment-number lock the database's own trigger takes for any
//! writer, and its notification work has its own bounded lane.
//!
//! The comment's text is held in `CommentText`, which cannot be printed.
//! Database errors are never formatted here either: PostgreSQL's detail for a
//! unique violation on (zid, txt) contains the text.
use crate::first_contact_claim::Claim;
use crate::post_comments_contract as contract;
use crate::post_comments_decision::{Admitted, Decision, Existing, Live, Row, Writable, decide};
use crate::post_comments_text::CommentText;
use crate::post_votes::{self, FirstContact, Turned, wait};
use crate::{
    config, db,
    http::{Outgoing, Request},
    js::{self, Js},
    route::{self, App, Res},
    votes::{StorageConvention, VoteChoice},
};
use anyhow::{Context, Result};
use polis_auth::{Uid, Zid, admission as join, participant};
use postgres::Client;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[path = "post_comments_classify.rs"]
pub(crate) mod classify;

pub const PATH: &str = contract::PATH;
pub(crate) const MAX_BODY_BYTES: usize = 65536;
pub(crate) const ADMISSION_DEADLINE: Duration = Duration::from_millis(250);
/// How long the reply waits for the dispatched write. Longer than the wait
/// for a writer connection plus the insert's statement bound, so that an
/// insert PostgreSQL refuses at either of the pool's bounds is reported, and
/// handed back to Node, before the deadline answers "unknown".
pub(crate) const DISPATCH_DEADLINE: Duration = Duration::from_millis(1500);
const BACKGROUND_MAX_PENDING: usize = 64;

pub(crate) struct Writer {
    pool: Arc<db::Pool>,
    reads: Arc<db::Pool>,
    background: Arc<Background>,
    verifier: participant::Verifier,
    admins: Vec<i32>,
    /// `POLIS_API_POST_COMMENTS_SEEDS`: a moderator's seed comment is
    /// written here, not handed back.
    seeds: bool,
    conversations: post_votes::Conversations,
    config_digest: String,
    /// `POLIS_API_POST_COMMENTS_MODERATION_EMAIL`: a strict conversation's
    /// comment is written here, and its moderators emailed after it is stored
    /// (`email`). None, it is handed back.
    email: Option<Arc<email::Mailer>>,
    /// `POLIS_API_POST_COMMENTS_IDENTITY_NO_WRITE` (`IDENTITY_SWITCH`): a member token in a
    /// Treevite conversation whose row is the token's is admitted, as the
    /// vote writer's identity switch admits it. Off, it is handed back.
    identity: bool,
    /// `POLIS_API_POST_COMMENTS_FIRST_CONTACT` (`FIRST_CONTACT_SWITCH`): a comment with
    /// no token, and an anonymous member token whose row is gone, create the
    /// person and return its token, on a pool of the first contact's own.
    /// None, both are handed back exactly as before the switch existed.
    first_contact: Option<FirstContact>,
    /// The time the transaction's statements may take in all: the insert
    /// pool's statement bound.
    budget: Duration,
    reasons: Mutex<BTreeMap<&'static str, u64>>,
    /// `POLIS_API_POST_COMMENTS_WAIT=1` (`WAIT_SWITCH`): admission and the
    /// insert wait for their connections, and the reply for the comment,
    /// within `wait`'s bounds, instead of handing the request back at 100 ms
    /// and 250 ms. Off, every bound is what it was before the switch existed.
    wait: bool,
}

/// The insert and the author's vote: four connections, 100 ms to get one,
/// one second per statement, and the writer pool's 100 ms lock wait.
fn writer_limits() -> db::Limits {
    db::Limits {
        size: 4,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_millis(1000),
        max_lifetime: Duration::from_secs(300),
    }
}

/// Admission: two read-only connections, 100 ms to get one, 100 ms a read.
fn read_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The notification task and the author's last interaction: two connections.
fn background_limits() -> db::Limits {
    db::Limits {
        size: 2,
        ..writer_limits()
    }
}

impl Writer {
    fn new(
        connector: impl Fn(&str) -> Result<polis_queue_adapter::jobs::transport::Connector>,
        verifier: participant::Verifier,
        admins: Vec<i32>,
        waiting: bool,
        seeds: bool,
    ) -> Result<Self> {
        let (insert, admission) = if waiting {
            (
                wait::comment_insert(writer_limits()),
                wait::admission_reads(read_limits()),
            )
        } else {
            (writer_limits(), read_limits())
        };
        let mut writer = Self {
            pool: db::Pool::writer(connector("polis-api-post-comments/1")?, insert),
            reads: db::Pool::new(connector("polis-api-comment-reads/1")?, admission),
            background: Background::new(db::Pool::writer(
                connector("polis-api-comment-notifications/1")?,
                background_limits(),
            )),
            verifier,
            admins,
            seeds,
            conversations: post_votes::Conversations::Listed(Default::default()),
            config_digest: String::new(),
            email: None,
            identity: false,
            first_contact: None,
            budget: writer_limits().statement_timeout,
            reasons: Mutex::default(),
            wait: waiting,
        };
        writer.refresh_config_digest();
        Ok(writer)
    }

    /// The first contact's pool, for the tests.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn first_contact_pool(&self) -> Option<&Arc<db::Pool>> {
        self.first_contact.as_ref().map(|first| &first.pool)
    }

    /// The first contact's second-look pool, for the tests.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn first_contact_looks(&self) -> Option<&Arc<db::Pool>> {
        self.first_contact.as_ref().map(|first| &first.looks)
    }

    /// The live handler with its identity switches, for the tests.
    pub(crate) fn refresh_config_digest(&mut self) {
        self.config_digest = post_votes::classify::config_digest(
            &self.conversations,
            &[
                self.identity,
                self.first_contact.is_some(),
                self.wait,
                self.seeds,
                self.email.is_some(),
            ],
        );
    }

    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn with_identity(
        mut self,
        identity: bool,
        first_contact: Option<FirstContact>,
    ) -> Self {
        self.identity = identity;
        self.first_contact = first_contact;
        self.refresh_config_digest();
        self
    }

    /// The live handler with the moderators' email (`email::SWITCH`).
    fn with_email(mut self, mailer: Arc<email::Mailer>) -> Self {
        self.email = Some(mailer);
        self.refresh_config_digest();
        self
    }

    /// Every pool the live handler builds: the insert's, admission's and the
    /// notification work's. No rest pattern: a new field must be classified
    /// for this inventory.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn startup_pools(&self) -> [&Arc<db::Pool>; 3] {
        let Self {
            pool,
            reads,
            background,
            verifier: _,
            admins: _,
            seeds: _,
            conversations: _,
            config_digest: _,
            // Built only with the email switch, which these inventories never
            // set; its own pool is counted by its own tests.
            email: _,
            // Built only with the first-contact switch, which these
            // inventories never set.
            identity: _,
            first_contact: _,
            budget: _,
            reasons: _,
            wait: _,
        } = self;
        let Background {
            pool: background_pool,
            admitted: _,
            dropped: _,
        } = background.as_ref();
        [pool, reads, background_pool]
    }

    pub(crate) fn set_revocations(&mut self, snapshot: Arc<polis_auth::revocation::Revocations>) {
        self.verifier.set_revocations(snapshot);
    }

    pub(crate) fn check_revocation(&self, raw: &str, now: u64) -> Result<(), polis_auth::Refusal> {
        self.verifier.check_revocation(raw, now)
    }

    fn admission(&self) -> Admission<'_> {
        Admission {
            verifier: &self.verifier,
            reads: &self.reads,
            admins: &self.admins,
            deadline: if self.wait {
                wait::ADMISSION
            } else {
                ADMISSION_DEADLINE
            },
            seeds: self.seeds,
            identity: self.identity,
            first_contact: self.first_contact.is_some(),
        }
    }

    /// How long a dispatched comment's reply waits for it.
    fn reply_deadline(&self) -> Duration {
        if self.wait {
            wait::COMMENT_REPLY
        } else {
            DISPATCH_DEADLINE
        }
    }

    fn count(&self, reason: &'static str) {
        *self
            .reasons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(reason)
            .or_default() += 1;
    }

    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn counted(&self, reason: &'static str) -> u64 {
        self.reasons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(reason)
            .copied()
            .unwrap_or_default()
    }
}

/// What `POLIS_API_POST_COMMENTS` asks for. Unset, empty or `0` is off;
/// another value than `1` or `observe` is a startup error, never a silent
/// off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    Off,
    Live,
    Observe,
}

fn parse_switch(value: Option<&str>) -> Result<Switch> {
    match value {
        None | Some("" | "0") => Ok(Switch::Off),
        Some("1") => Ok(Switch::Live),
        Some("observe") => Ok(Switch::Observe),
        Some(_) => anyhow::bail!("POLIS_API_POST_COMMENTS must be unset, 0, 1 or observe"),
    }
}

/// What `POLIS_API_POST_COMMENTS_SEEDS` asks of the live handler: unset,
/// empty or `0` hands every request carrying the seed flag back to Node;
/// `1` writes a moderator's seed as Node does. Another value is a startup
/// error, never a silent off.
fn parse_seeds(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("POLIS_API_POST_COMMENTS_SEEDS must be unset, 0 or 1"),
    }
}

/// What a role does with the seed switch. Only the live handler reads it:
/// the shadow role observes seed comments whatever it says, so `1` there
/// is refused rather than ignored.
fn seeds_mode(switch: Switch, seeds: bool) -> Result<bool> {
    match (switch, seeds) {
        (Switch::Observe, true) => anyhow::bail!(
            "POLIS_API_POST_COMMENTS_SEEDS is the live handler's switch: the shadow role observes seed comments without it"
        ),
        (_, seeds) => Ok(seeds),
    }
}

/// The live handler's identity switch: unset, empty or `0` is off; `1`
/// admits a Treevite member whose row is the token's. Another value is a
/// startup error.
pub(crate) const IDENTITY_SWITCH: &str = "POLIS_API_POST_COMMENTS_IDENTITY_NO_WRITE";

/// The live handler's first-contact switch: unset, empty or `0` is off; `1`
/// creates the person for a comment with no token (refused first, with
/// nothing written, in a closed conversation) and a new participant and
/// token for an anonymous member token whose row is gone, as the vote
/// writer's first contact does. It requires the identity switch and the
/// participant signing key. Another value is a startup error.
pub(crate) const FIRST_CONTACT_SWITCH: &str = "POLIS_API_POST_COMMENTS_FIRST_CONTACT";

fn parse_flag(name: &str, value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("{name} must be unset, 0 or 1"),
    }
}

/// What a role does with the two identity switches: only the live handler
/// reads them (observe mode refuses either rather than ignore it), and the
/// first contact needs the identity switch beside it.
fn identity_modes(switch: Switch, identity: bool, first_contact: bool) -> Result<(bool, bool)> {
    anyhow::ensure!(
        switch != Switch::Observe || !(identity || first_contact),
        "{IDENTITY_SWITCH} and {FIRST_CONTACT_SWITCH} are the live handler's switches: the shadow role observes without them"
    );
    anyhow::ensure!(
        !first_contact || identity,
        "{FIRST_CONTACT_SWITCH}=1 requires {IDENTITY_SWITCH}=1 and POLIS_API_POST_COMMENTS=1"
    );
    Ok((identity, first_contact))
}

/// What a role does with a switch. The main role builds the live handler for
/// `1` and refuses `observe`; the shadow role accepts `observe` and refuses
/// `1`.
fn mode(role: crate::shadow::Role, switch: Switch) -> Result<Switch> {
    match (role, switch) {
        (crate::shadow::Role::Main, Switch::Observe) => anyhow::bail!(
            "POLIS_API_POST_COMMENTS=observe is accepted only by the shadow role (POLIS_API_ROLE=shadow)"
        ),
        (crate::shadow::Role::Shadow, Switch::Live) => anyhow::bail!(
            "the shadow role never builds the live comment writer: POLIS_API_POST_COMMENTS=1 is refused there"
        ),
        (_, switch) => Ok(switch),
    }
}

pub(crate) enum Configured {
    Off,
    Live(Box<Writer>),
    /// Built only by the shadow role: admission and the read-back of what
    /// Node stored, on read-only pools, and nothing that can write.
    Observe(Box<Observer>),
}

/// The comment handler this process's role builds: the live handler in the
/// main role, the observer in the shadow role. Both share every startup
/// condition below, and both verify participant tokens with the key in
/// POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE when that is set, and otherwise
/// with the participant keys the process loaded at startup.
/// The live writer's wait switch (`wait`). Unset, empty or `0` is off:
/// admission, the insert and the reply keep the bounds they had before the
/// switch existed. `1` waits, on the writer's own pools, within `wait`'s
/// bounds. Read only by the main role, and accepted only beside
/// `POLIS_API_POST_COMMENTS=1`; another value is a startup error.
pub(crate) const WAIT_SWITCH: &str = "POLIS_API_POST_COMMENTS_WAIT";

pub(crate) fn configure(
    role: crate::shadow::Role,
    keys: Option<&polis_auth::keys::Keys>,
) -> Result<Configured> {
    let value = std::env::var("POLIS_API_POST_COMMENTS").ok();
    let switch = mode(role, parse_switch(value.as_deref())?)?;
    // The wait switch: never read by the shadow role.
    let waiting = role == crate::shadow::Role::Main && wait::switch(WAIT_SWITCH)?;
    anyhow::ensure!(
        !waiting || switch == Switch::Live,
        "{WAIT_SWITCH}=1 requires POLIS_API_POST_COMMENTS=1"
    );
    // A stop drains dispatched work only; the wait lengthens the insert.
    anyhow::ensure!(
        !waiting
            || wait::fits_drain(
                &wait::comment_insert(writer_limits()),
                crate::shutdown::DRAIN_BOUND
            ),
        "{WAIT_SWITCH}=1 needs a stop drain of at least {:?}, the comment insert at its longest; this build drains for {:?}",
        wait::dispatched_worst(&wait::comment_insert(writer_limits())),
        crate::shutdown::DRAIN_BOUND
    );
    if switch == Switch::Off {
        return Ok(Configured::Off);
    }
    let seeds = seeds_mode(
        switch,
        parse_seeds(
            std::env::var("POLIS_API_POST_COMMENTS_SEEDS")
                .ok()
                .as_deref(),
        )?,
    )?;
    let (identity, first_contact) = identity_modes(
        switch,
        parse_flag(
            IDENTITY_SWITCH,
            std::env::var(IDENTITY_SWITCH).ok().as_deref(),
        )?,
        parse_flag(
            FIRST_CONTACT_SWITCH,
            std::env::var(FIRST_CONTACT_SWITCH).ok().as_deref(),
        )?,
    )?;
    let moderation_email = email::mode(
        switch == Switch::Observe,
        email::parse_switch(std::env::var(email::SWITCH).ok().as_deref())?,
    )?;
    // Node detects a comment's language when its translation setting is on.
    // That provider stays Node's: an absent setting does not mean off.
    anyhow::ensure!(
        std::env::var("SHOULD_USE_TRANSLATION_API").ok().as_deref() == Some("false"),
        "post comments requires SHOULD_USE_TRANSLATION_API=false"
    );
    let dsn = std::env::var("POLIS_API_POST_COMMENTS_DATABASE_URL")
        .context("post comments requires an explicit primary database")?;
    let key = match std::env::var("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE")
        .ok()
        .filter(|path| !path.is_empty())
    {
        Some(path) => Some(std::fs::read(path)?),
        None => None,
    };
    let issuer = std::env::var("POLIS_JWT_ISSUER")?;
    let audience = std::env::var("POLIS_JWT_AUDIENCE")?;
    let verifier = match (key, keys) {
        (Some(key), _) => participant::Verifier::new(&key, &issuer, &audience),
        (None, Some(keys)) => keys.verifier(&issuer, &audience),
        (None, None) => anyhow::bail!(
            "post comments requires the participant public key: POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE, or the participant keys the process loads (JWT_PUBLIC_KEY or JWT_PUBLIC_KEY_PATH)"
        ),
    }
    .context("invalid participant verifier configuration")?;
    let admins: Vec<i32> =
        serde_json::from_str(&std::env::var("ADMIN_UIDS").unwrap_or_else(|_| "[]".into()))?;
    if switch == Switch::Observe {
        return observe::build(&dsn, verifier, admins);
    }
    let mut writer = Writer::new(
        |name| config::connector_for_dsn(&dsn, name),
        verifier,
        admins,
        waiting,
        seeds,
    )?;
    if moderation_email {
        writer = writer.with_email(email::Mailer::from_env(|name| {
            config::connector_for_dsn(&dsn, name)
        })?);
    }
    const LIST: &str = "POLIS_API_POST_COMMENTS_CONVERSATIONS";
    let codes = std::env::var_os(LIST);
    writer.conversations = post_votes::Conversations::parse_setting(
        LIST,
        codes.as_ref().map(|v| v.to_str().unwrap_or(",")),
    )?;
    writer.identity = identity;
    if first_contact {
        let keys = polis_auth::keys::Keys::from_env()
            .map_err(|error| anyhow::anyhow!("{FIRST_CONTACT_SWITCH}=1: {error:?}"))?;
        anyhow::ensure!(
            keys.private_key().is_some(),
            "{FIRST_CONTACT_SWITCH}=1 requires the participant signing key (JWT_PRIVATE_KEY or JWT_PRIVATE_KEY_PATH)"
        );
        post_votes::signer_matches_verifier(&keys, &writer.verifier, &issuer, &audience)?;
        writer.first_contact = Some(FirstContact {
            pool: db::Pool::writer(
                post_votes::first_contact_connector(config::connector_for_dsn(
                    &dsn,
                    "polis-api-comment-first-contact/1",
                )?),
                post_votes::first_contact_limits(),
            ),
            looks: db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-comment-commit-looks/1")?,
                post_votes::commit_look_limits(),
            ),
            keys: Arc::new(keys),
            issuer,
            audience,
        });
    }
    writer.refresh_config_digest();
    Ok(Configured::Live(Box::new(writer)))
}

/// What a request asks for, once its shape is admitted.
#[derive(Clone, Debug)]
struct Comment {
    text: CommentText,
    vote: Option<VoteChoice>,
    /// The request carried the seed flag. Whose seed it is, and so whether
    /// Node honours it, is admission's to say.
    seed: bool,
}

/// The request's shape, with the reason a request is handed back. Nothing
/// here reads the database or the token.
///
/// Body keys, one by one. `conversation_id`, `txt`, `vote` and `is_seed` are
/// the route's parameters. `pid` and `agid` are sent by the participation
/// clients on every comment and are not parameters of this route: Node never
/// reads them, and neither does this. `xid` is a parameter of the route and
/// selects another identity; `x_name`, `x_profile_image_url` and `x_email`
/// travel with it. Any other key is one no client of this repository sends.
#[cfg(test)]
fn request_reasoned(req: &Request) -> Result<(String, Comment), &'static str> {
    request_reasoned_with(req, false)
}

/// `request_reasoned`, and with `seeds` a request carrying the seed flag is
/// admitted to the next step instead of handed back: the live handler with
/// `POLIS_API_POST_COMMENTS_SEEDS` on, and observe mode.
fn request_reasoned_with(req: &Request, seeds: bool) -> Result<(String, Comment), &'static str> {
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
    // JSON: the command-line client's, the `fetch` client's, and the jQuery
    // client's as a browser's XMLHttpRequest rewrites its charset.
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
    // A syntax error's message names a position, never the body; it is
    // dropped all the same.
    let value: serde_json::Value = serde_json::from_slice(&req.body).map_err(|_| "shape_json")?;
    let obj = value.as_object().ok_or("shape_json")?;
    if obj.contains_key("xid") {
        return Err("xid_key");
    }
    if ["x_name", "x_profile_image_url", "x_email"]
        .iter()
        .any(|key| obj.contains_key(*key))
    {
        return Err("xid_profile_key");
    }
    if obj.keys().any(|key| {
        !matches!(
            key.as_str(),
            "conversation_id" | "txt" | "vote" | "is_seed" | "pid" | "agid"
        )
    }) {
        return Err("shape_keys");
    }
    let raw: contract::Request = serde_json::from_value(value).map_err(|_| "shape_json")?;
    let cid = raw
        .conversation_id
        .as_ref()
        .and_then(|v| crate::post_votes_contract::string(v, 100))
        .ok_or("shape_conversation_id")?;
    if cid.is_empty() || !cid.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("shape_conversation_id");
    }
    // Node answers 400 for each of these, in this order: the text, the vote,
    // the seed flag. The parsed fields are taken apart at once; the text goes
    // into the type that cannot be printed.
    let contract::ParsedFields { txt, vote, is_seed } =
        raw.parse_fields().map_err(|invalid| match invalid.0 {
            "txt" => "txt_invalid",
            "vote" => "vote_invalid",
            _ => "is_seed_invalid",
        })?;
    let text = CommentText::new(txt);
    if text.is_empty() {
        return Err("txt_empty");
    }
    if text.contains_nul() {
        return Err("txt_nul");
    }
    // Node honours the flag for a moderator and ignores it for anyone else.
    // Without `seeds` every request carrying it is handed back.
    let seed = is_seed == Some(true);
    if seed && !seeds {
        return Err("is_seed");
    }
    Ok((cid, Comment { text, vote, seed }))
}

/// Whether this process takes a request carrying the seed flag past its
/// shape: observe mode always, the live handler only with its seed switch.
fn seeds_accepted(app: &App) -> bool {
    app.post_comments_observe.is_some() || app.post_comments.as_ref().is_some_and(|w| w.seeds)
}

/// Why the route prelude answers a comment without reaching `handle`. Pure:
/// no database work.
fn ineligible(app: &App, req: &Request) -> Option<&'static str> {
    if app.post_comments.is_none() && app.post_comments_observe.is_none() {
        return Some("unconfigured");
    }
    eligible_request(
        req,
        seeds_accepted(app),
        app.production,
        app.dev_mode || app.use_network_host,
    )
    .err()
}

fn eligible_request(
    req: &Request,
    seeds: bool,
    production: bool,
    local: bool,
) -> Result<(String, Comment), &'static str> {
    if !production {
        return Err("not_production");
    }
    let parsed = request_reasoned_with(req, seeds)?;
    if !(local || req.headers.get("x-forwarded-proto") == Some("https")) {
        return Err("not_https");
    }
    Ok(parsed)
}

pub(crate) fn eligible(app: &App, req: &Request) -> bool {
    // Cookies neither authenticate nor disqualify a caller. handle still
    // requires a supported verified Bearer and membership before dispatch.
    match ineligible(app, req) {
        None => true,
        Some(reason) => {
            if let Some(writer) = &app.post_comments {
                writer.count(reason);
            }
            false
        }
    }
}

/// What admission uses.
struct Admission<'a> {
    verifier: &'a participant::Verifier,
    reads: &'a Arc<db::Pool>,
    admins: &'a [i32],
    /// How long admission may take: `ADMISSION_DEADLINE`, or with the wait
    /// switch `wait::ADMISSION`.
    deadline: Duration,
    /// Requests carrying the seed flag reach admission.
    seeds: bool,
    /// The identity switch: Treevite members whose row is the token's.
    identity: bool,
    /// The first-contact switch: no token, and a member whose row is gone.
    first_contact: bool,
}

/// A database error with nothing of the statement, its parameters or the
/// server's message left in it: only the SQLSTATE.
fn scrub(error: anyhow::Error) -> anyhow::Error {
    match error
        .downcast_ref::<postgres::Error>()
        .and_then(postgres::Error::code)
    {
        Some(code) => anyhow::anyhow!("comment admission read failed: SQLSTATE {}", code.code()),
        None => anyhow::anyhow!("comment admission read failed"),
    }
}

/// The admission read. One statement gives the conversation's settings,
/// whether the author moderates it (its owner, or a user on the owner's
/// site), and the comment that already has this text, if any: its number,
/// author and time, so that a later reader of the same statement can tell
/// whose row it is.
///
/// Every part is a lookup by key whatever the planner's statistics say: the
/// conversation by its number, the two users each in a scalar subquery by
/// user number (a subquery cannot be planned as a merge over the users
/// table, which a join can), and the comment by the unique key on
/// (zid, txt).
const ADMISSION: &str =
    "select c.is_active, c.strict_moderation, c.xid_required, c.use_xid_whitelist,
     (select site_id from users where uid = $2) = (select site_id from users where uid = c.owner),
     m.tid, m.pid, m.created
     from conversations c
     left join comments m on m.zid = c.zid and m.txt = $3
     where c.zid = $1";

/// A request that is not a member's: which of the two reasons. The member
/// lookup (`polis_auth::participant::resolve`) leaves out every conversation
/// with Treevite, member or not.
const TREEVITE: &str = "select treevite_enabled from conversations where zid = $1";

/// Who a request is, once its token is read.
enum Caller {
    /// A verified participant token for this conversation.
    Member(participant::Verified),
    /// No token, with the first-contact switch on.
    New,
}

/// Admission's placeholder until the transaction creates the participant.
/// `Writable::authored` replaces it before the comment is inserted.
const UNASSIGNED_PARTICIPANT_ID: i32 = -1;

/// The person a first contact creates, inside the transaction that stores
/// its comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewPerson {
    /// No token: a new anonymous user and its participant.
    Anonymous,
    /// An anonymous member token whose participant row is gone: a new
    /// participant for the token's user (the vote writer's rule,
    /// `post_votes::rejoin_turn`).
    Rejoin(Uid),
}

/// A request admission does not admit: handed back for its reason (with the
/// conversation when it is known), or answered with Node's refusal before
/// anything is written. Only the identity switches answer.
enum Turn {
    Back(&'static str, Option<i32>),
    Answer(u16, &'static str),
}

/// Admission's reads, on the read-only pool. A member's participant number
/// comes from its token's row; with the identity switch a Treevite member
/// whose row is the token's is found too, as the vote writer finds it. With
/// the first-contact switch, a request with no token is admitted as a person
/// to create when the vote writer's first-contact decision would create one
/// (`post_votes::first_contact_turn`), and an anonymous member token whose row
/// is gone as a new participant for its user. Nothing is written here.
#[allow(clippy::too_many_arguments)]
fn admit(
    c: &mut Client,
    cid: &str,
    caller: &Caller,
    text: &CommentText,
    seed: bool,
    identity_on: bool,
    first_contact: bool,
    admins: &[i32],
) -> Result<Result<(Admitted, Option<NewPerson>), Turn>> {
    let Some(zid) = db::zid_for_conversation_id(c, cid)? else {
        return Ok(Err(Turn::Back("unknown_conversation", None)));
    };
    let (pid, uid, person) = match caller {
        Caller::New => {
            match post_votes::first_contact_turn(c, zid, &join::Identity::Anonymous, admins)? {
                Turned::FirstContact { .. } => {
                    (UNASSIGNED_PARTICIPANT_ID, 0, Some(NewPerson::Anonymous))
                }
                Turned::Answer(status, code) => return Ok(Err(Turn::Answer(status, code))),
                Turned::Back(reason) => return Ok(Err(Turn::Back(reason, Some(zid)))),
                Turned::Rejoin { .. } | Turned::RowGone { .. } => {
                    return Ok(Err(Turn::Back("no_token", Some(zid))));
                }
            }
        }
        Caller::Member(identity) => {
            let pid = if identity_on {
                participant::resolve_member(c, Zid(zid), identity)?
            } else {
                participant::resolve(c, Zid(zid), identity)?
            };
            match pid {
                Some(pid) => (pid.0 as i32, identity.uid().0, None),
                None => match rejoin(c, zid, identity, first_contact, admins)? {
                    Some(Ok(())) => (
                        UNASSIGNED_PARTICIPANT_ID,
                        identity.uid().0,
                        Some(NewPerson::Rejoin(identity.uid())),
                    ),
                    Some(Err(turn)) => return Ok(Err(turn)),
                    None => {
                        let treevite = c
                            .query_opt(TREEVITE, &[&zid])?
                            .map(|row| row.try_get::<_, Option<bool>>(0))
                            .transpose()?
                            .flatten()
                            .unwrap_or(false);
                        return Ok(Err(Turn::Back(
                            if treevite {
                                "treevite"
                            } else {
                                "not_a_participant"
                            },
                            Some(zid),
                        )));
                    }
                },
            }
        }
    };
    let row = c.query_one(ADMISSION, &[&zid, &uid, text])?;
    let flag = |index: usize| -> Result<bool> {
        Ok(row.try_get::<_, Option<bool>>(index)?.unwrap_or(false))
    };
    // A moderator's comment starts approved, and may be a seed. Only a
    // moderator's seed is modelled; a moderator's other comments stay
    // Node's. A seed flag from anyone else is ignored, as Node ignores it.
    // A person a first contact creates moderates nothing.
    let moderator = flag(4)?;
    if moderator && !seed {
        return Ok(Err(Turn::Back("moderator", Some(zid))));
    }
    if flag(2)? {
        return Ok(Err(Turn::Back("xid_required", Some(zid))));
    }
    if flag(3)? {
        return Ok(Err(Turn::Back("xid_allowlist", Some(zid))));
    }
    let existing = match row.try_get::<_, Option<i32>>(5)? {
        Some(tid) => Some(Existing {
            tid,
            pid: row.try_get(6)?,
            created: row.try_get(7)?,
        }),
        None => None,
    };
    Ok(Ok((
        Admitted {
            zid,
            pid,
            uid,
            active: flag(0)?,
            strict: flag(1)?,
            existing,
            seed: moderator && seed,
        },
        person,
    )))
}

/// An anonymous member token whose participant row is gone, with the
/// first-contact switch: a new participant row and a new token,
/// through the vote writer's own reads (`post_votes::rejoin_turn`), which also
/// refuse a closed conversation first. None where the rule does not reach
/// (the switch off, a signed-in member's token, a row that is not simply
/// gone): handed back as before.
fn rejoin(
    c: &mut Client,
    zid: i32,
    identity: &participant::Verified,
    first_contact: bool,
    admins: &[i32],
) -> Result<Option<Result<(), Turn>>> {
    if !first_contact || identity.kind != participant::Kind::Anonymous {
        return Ok(None);
    }
    Ok(match post_votes::rejoin_turn(c, zid, identity, admins)? {
        Turned::Rejoin { .. } => Some(Ok(())),
        Turned::Answer(status, code) => Some(Err(Turn::Answer(status, code))),
        Turned::Back("not_a_participant")
        | Turned::FirstContact { .. }
        | Turned::RowGone { .. } => None,
        Turned::Back(reason) => Some(Err(Turn::Back(reason, Some(zid)))),
    })
}

/// Why a token was not accepted, from its unverified payload. A label for
/// the hand-back only: it admits nothing.
fn token_reason(authorization: &str, cid: &str) -> &'static str {
    let Some(payload) = polis_auth::observability::credential_hints(authorization) else {
        return "token_refused";
    };
    if payload.get("xid").is_some() || payload.get("xid_participant").is_some() {
        return "token_xid";
    }
    if payload.get("anonymous_participant").is_none()
        && payload.get("standard_user_participant").is_none()
    {
        // An account's own token: Node may provision the user from it.
        return "token_oidc";
    }
    if payload
        .get("conversation_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|issued_for| issued_for != cid)
    {
        return "token_other_conversation";
    }
    "token_refused"
}

/// A request admission accepted, and what Node would do with it.
#[derive(Debug)]
struct Prepared {
    decision: Decision,
    /// The person a first contact creates; None for a member.
    person: Option<NewPerson>,
    #[allow(dead_code)]
    admission: Duration,
}

/// A request handed back before any decision, or answered with Node's
/// refusal before anything is written (`answer`).
#[derive(Debug)]
struct Refused {
    reason: &'static str,
    /// The conversation, when admission resolved it.
    #[allow(dead_code)]
    zid: Option<i32>,
    admission: Option<Duration>,
    /// Node's status and code for a refusal Node makes before it writes
    /// anything; only the identity switches give one.
    answer: Option<(u16, &'static str)>,
}

impl Refused {
    fn before_admission(reason: &'static str) -> Self {
        Self {
            reason,
            zid: None,
            admission: None,
            answer: None,
        }
    }
}

/// A request admission accepted, before any decision is taken from it.
struct Checked {
    admitted: Admitted,
    text: CommentText,
    vote: Option<VoteChoice>,
    /// The request carried the seed flag (`admitted.seed` says whether it
    /// is a moderator's seed).
    seed: bool,
    /// The person a first contact creates; None for a member.
    person: Option<NewPerson>,
    admission: Duration,
}

/// Everything before the decision: the request's shape, the token, the admin
/// refusal, and admission under its deadline.
async fn prepare(writer: Admission<'_>, req: &Request) -> Result<Prepared, Refused> {
    let Checked {
        admitted,
        text,
        vote,
        seed: _,
        person,
        admission,
    } = check(writer, req).await?;
    Ok(Prepared {
        decision: decide(&admitted, text, vote),
        person,
        admission,
    })
}

/// `prepare` up to the decision, for the live handler and for observe mode
/// alike: the same shape check, token verification, admin refusal and
/// admission statement, under the same deadline. A request with no token is
/// admitted only with the first-contact switch, which observe mode never has.
async fn check(writer: Admission<'_>, req: &Request) -> Result<Checked, Refused> {
    let (cid, comment) =
        request_reasoned_with(req, writer.seeds).map_err(Refused::before_admission)?;
    let caller = match req.headers.get("authorization") {
        None if writer.first_contact => Caller::New,
        None => return Err(Refused::before_admission("no_token")),
        Some(auth) => {
            let Some(identity) =
                writer
                    .verifier
                    .verify(auth, &cid, (crate::clock::now_ms() / 1000.0) as u64)
            else {
                return Err(Refused::before_admission(token_reason(auth, &cid)));
            };
            if writer.admins.contains(&identity.uid().0) {
                return Err(Refused::before_admission("admin"));
            }
            Caller::Member(identity)
        }
    };
    let Comment { text, vote, seed } = comment;
    let started = tokio::time::Instant::now();
    let lookup = text.clone();
    let (identity_on, first_contact) = (writer.identity, writer.first_contact);
    let admins = writer.admins.to_vec();
    let admission = tokio::time::timeout(
        writer.deadline,
        writer.reads.with(move |c| {
            admit(
                c,
                &cid,
                &caller,
                &lookup,
                seed,
                identity_on,
                first_contact,
                &admins,
            )
            .map_err(scrub)
        }),
    )
    .await;
    let admission_time = started.elapsed();
    let refused = |reason, zid, answer| Refused {
        reason,
        zid,
        admission: Some(admission_time),
        answer,
    };
    let (admitted, person) = match admission {
        Ok(Ok(Ok(admitted))) => admitted,
        Ok(Ok(Err(Turn::Back(reason, zid)))) => return Err(refused(reason, zid, None)),
        Ok(Ok(Err(Turn::Answer(status, code)))) => {
            return Err(refused("answered", None, Some((status, code))));
        }
        Ok(Err(_)) => return Err(refused("admission_unavailable", None, None)),
        Err(_) => return Err(refused("admission_timeout", None, None)),
    };
    Ok(Checked {
        admitted,
        text,
        vote,
        seed,
        person,
        admission: admission_time,
    })
}

/// The comment row, as Node inserts it: `tid` null for the `tid_auto`
/// trigger, which assigns the number under the conversation's comment-number
/// lock and holds that lock until the transaction ends. Only a
/// `Writable` can be inserted, and no strict conversation's row is one.
/// `mod` and `is_seed` are the row's: a moderator's seed is approved on
/// arrival and marked a seed.
fn insert(
    c: &mut impl postgres::GenericClient,
    writable: &Writable,
) -> Result<i32, postgres::Error> {
    let row = writable.row();
    let (moderation, is_seed) = (row.moderation(), row.is_seed());
    c.query_one(
        "insert into comments
         (pid, zid, txt, velocity, active, mod, uid, anon, is_seed, created, tid, lang, lang_confidence)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, default, null, null, null)
         returning tid",
        &[
            &row.pid,
            &row.zid,
            &row.text,
            &crate::post_comments_decision::VELOCITY,
            &Row::ACTIVE,
            &moderation,
            &row.uid,
            &Row::ANON,
            &is_seed,
        ],
    )?
    .try_get(0)
}

/// Node's answers to a failed insert. Only the text's own unique key, under
/// either of the names it has across installations, is a duplicate; the
/// comment-number key is not.
fn classify(error: &postgres::Error) -> (u16, &'static str) {
    if let Some(e) = error.as_db_error() {
        use postgres::error::SqlState;
        if *e.code() == SqlState::UNIQUE_VIOLATION
            && matches!(
                e.constraint(),
                Some("comments_zid_txt_key" | "comments_txt_unique_constraint")
            )
        {
            return (409, "polis_err_post_comment_duplicate");
        }
        if *e.code() == SqlState::FOREIGN_KEY_VIOLATION {
            return (
                500,
                if e.constraint() == Some("comments_zid_pid_fkey") {
                    "polis_err_post_comment_participant_race_condition"
                } else {
                    "polis_err_post_comment_constraint_violation"
                },
            );
        }
    }
    (500, "polis_err_post_comment")
}

/// A refusal of the comment's insert that proves nothing is stored, and the
/// reason it is handed back under. Node has neither of this pool's bounds:
/// it would have waited, and stored the comment.
///
/// The insert runs in a transaction this handler opened and has not asked
/// to commit. PostgreSQL answers a statement with an error of severity ERROR
/// only by aborting its transaction, which can then only be rolled back.
/// Both codes below are the handler's own bounds: `55P03` when a lock wait
/// runs out (the comment-number lock, or any other lock the insert waits
/// for), `57014` when the statement is cancelled at its time bound.
///
/// A fatal error or a closed connection is not the statement's refusal, and
/// a code from a server too old to send the severity is not trusted: those
/// stay answered, as does every other error of the insert, with Node's
/// answer to it.
fn refusal(error: &postgres::Error) -> Option<&'static str> {
    use postgres::error::{Severity, SqlState};
    let e = error.as_db_error()?;
    if e.parsed_severity() != Some(Severity::Error) {
        return None;
    }
    if *e.code() == SqlState::LOCK_NOT_AVAILABLE {
        Some("insert_lock_timeout")
    } else if *e.code() == SqlState::QUERY_CANCELED {
        Some("insert_canceled")
    } else {
        None
    }
}

/// What stopped the author's vote before any commit was asked for, and the
/// reason the request is handed back under. The comment's insert is in the
/// same transaction, so it is rolled back with the vote and nothing is
/// stored: Node, asked instead, stores the comment and answers a failing vote
/// in its own way. Only PostgreSQL's own ERROR for a statement counts; a
/// closed connection or a fatal error is answered, never handed back.
fn vote_refusal(error: &postgres::Error) -> Option<&'static str> {
    use postgres::error::{Severity, SqlState};
    let e = error.as_db_error()?;
    if e.parsed_severity() != Some(Severity::Error) {
        return None;
    }
    Some(if *e.code() == SqlState::LOCK_NOT_AVAILABLE {
        "author_vote_lock_timeout"
    } else if *e.code() == SqlState::QUERY_CANCELED {
        "author_vote_canceled"
    } else {
        "author_vote_refused"
    })
}

/// The conversation was closed, or gone, when the vote read it again.
#[derive(Debug)]
struct ClosedBeforeVote;
impl std::fmt::Display for ClosedBeforeVote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the conversation is closed")
    }
}
impl std::error::Error for ClosedBeforeVote {}

/// The author's vote on their own comment: after the comment's insert, in
/// the same transaction, and only when the request carries a vote. Node's
/// vote function reads the conversation again first and refuses a closed
/// one; so does this. The stored value comes
/// from the vote convention, never from the wire value. Like the insert, it
/// takes a `Writable`: nothing can be written for a strict conversation's row.
fn author_vote(
    c: &mut impl postgres::GenericClient,
    writable: &Writable,
    tid: i32,
    choice: VoteChoice,
) -> Result<()> {
    author_vote_under(c, writable, tid, choice, StorageConvention::CURRENT)
}

/// `author_vote` under a stated storage convention. The live path passes the
/// current one, the value the comment contract's `author_vote` gives. The
/// convention is a parameter so that a test can run this same write under the
/// convention whose numbers differ from the wire's: there a write that stored
/// the wire value in place of the convention's stores the opposite choice,
/// which no test can see while the two give the same numbers.
fn author_vote_under(
    c: &mut impl postgres::GenericClient,
    writable: &Writable,
    tid: i32,
    choice: VoteChoice,
    convention: StorageConvention,
) -> Result<()> {
    let active = c
        .query_opt(
            "select is_active from conversations where zid = $1",
            &[&writable.row().zid],
        )?
        .map(|row| row.try_get::<_, Option<bool>>(0))
        .transpose()?
        .flatten()
        .unwrap_or(false);
    if !active {
        return Err(anyhow::Error::new(ClosedBeforeVote));
    }
    insert_author_vote(c, writable, tid, i16::try_from(convention.encode(choice))?)
}

/// `stored` is a value of the storage convention. Weight 0 and no priority,
/// as Node passes them; the insert rule on the table keeps the latest-vote
/// row.
fn insert_author_vote(
    c: &mut impl postgres::GenericClient,
    writable: &Writable,
    tid: i32,
    stored: i16,
) -> Result<()> {
    let row = writable.row();
    c.execute(
        "insert into votes (pid, zid, tid, vote, weight_x_32767, high_priority, created)
         values ($1, $2, $3, $4, $5, $6, default)",
        &[&row.pid, &row.zid, &tid, &stored, &0_i16, &false],
    )?;
    Ok(())
}

/// What the dispatched work did.
#[derive(Debug, PartialEq, Eq)]
enum Stored {
    Tid(i32),
    /// Node's answer to the same failure of the insert, with nothing stored;
    /// or 500 when what was stored is not known (a commit that failed, a
    /// connection that ended).
    Failed(u16, &'static str),
    /// PostgreSQL refused a statement before any commit was asked for:
    /// nothing is stored.
    Refused(&'static str),
}

/// The transaction's own bounds, as the vote writer's append sets them: the
/// lock wait, the pool's statement bound and a bound on sitting idle inside
/// the transaction.
const TRANSACTION_BOUNDS: &str = "SET LOCAL lock_timeout='100ms';
     SET LOCAL statement_timeout FROM CURRENT;
     SET LOCAL idle_in_transaction_session_timeout='1s'";

/// The comment and then its author's vote, in one transaction on one writer
/// connection: both are stored or neither is. No error is formatted: its
/// detail can hold the text.
///
/// Until `commit` is called nothing can be stored, so a statement PostgreSQL
/// refuses before it is either answered as Node answers the same error of
/// the insert, or handed back (`refusal`, `vote_refusal`, and a conversation
/// found closed by the vote's second read). A commit that fails is never
/// handed back: 500, with what is stored unknown.
///
/// `budget` is the time the statements may take in all, so that a refusal
/// reaches the reply before its deadline: the insert runs under the pool's
/// statement bound, and the vote's two statements share what the insert left.
#[cfg(all(test, feature = "db-tests"))]
fn store(c: &mut Client, writable: &Writable, budget: Duration) -> Stored {
    let unknown = Stored::Failed(500, "polis_err_post_comment");
    let insert_failed = |error: &postgres::Error| match refusal(error) {
        Some(reason) => Stored::Refused(reason),
        None => {
            let (status, code) = classify(error);
            Stored::Failed(status, code)
        }
    };
    let mut tx = match c
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::ReadCommitted)
        .start()
    {
        Ok(tx) => tx,
        Err(error) => return insert_failed(&error),
    };
    if let Err(error) = tx.batch_execute(TRANSACTION_BOUNDS) {
        return insert_failed(&error);
    }
    match store_in_transaction(&mut tx, writable, budget) {
        Stored::Tid(tid) => match tx.commit() {
            Ok(()) => Stored::Tid(tid),
            Err(_) => {
                end_failed_commit(c);
                unknown
            }
        },
        other => other,
    }
}

fn store_in_transaction(
    tx: &mut postgres::Transaction<'_>,
    writable: &Writable,
    budget: Duration,
) -> Stored {
    #[cfg(test)]
    tests::panic_point(writable);
    let began = Instant::now();
    let unknown = Stored::Failed(500, "polis_err_post_comment");
    let insert_failed = |error: &postgres::Error| match refusal(error) {
        Some(reason) => Stored::Refused(reason),
        None => {
            let (status, code) = classify(error);
            Stored::Failed(status, code)
        }
    };
    let vote_failed = |error: &postgres::Error| match vote_refusal(error) {
        Some(reason) => Stored::Refused(reason),
        None => Stored::Failed(500, "polis_err_post_comment"),
    };
    let tid = match insert(tx, writable) {
        Ok(tid) => tid,
        Err(error) => return insert_failed(&error),
    };
    #[cfg(test)]
    tests::panic_between(writable);
    if let Some(choice) = writable.row().vote {
        // Two statements follow; each may take half of what is left.
        let each = (budget.saturating_sub(began.elapsed()).as_millis() / 2).max(1);
        if let Err(error) = tx.batch_execute(&format!("SET LOCAL statement_timeout = {each}")) {
            return vote_failed(&error);
        }
        if let Err(error) = author_vote(tx, writable, tid, choice) {
            if error.is::<ClosedBeforeVote>() {
                return Stored::Refused("closed_before_vote");
            }
            return match error.downcast_ref::<postgres::Error>() {
                Some(error) => vote_failed(error),
                None => unknown,
            };
        }
    }
    Stored::Tid(tid)
}

/// After a COMMIT that failed. The driver counts a transaction as finished
/// from the moment it sends COMMIT, so it sends no ROLLBACK when the COMMIT
/// fails. If PostgreSQL refused the COMMIT statement itself (a cancel at the
/// statement bound, which for the vote's share of the second can be a few
/// milliseconds, or a cancel request, before the transaction was ended), the
/// session is still inside the aborted transaction; the pool would keep the
/// connection, and the next comment on it would fail at its BEGIN and be
/// answered 500 with nothing stored. A ROLLBACK ends that state. Where the
/// failed COMMIT already ended the transaction it is a warning and changes
/// nothing; on a connection that is gone it fails, and the pool drops the
/// connection. It never changes what the failed COMMIT stored, which stays
/// unknown.
#[cfg(all(test, feature = "db-tests"))]
fn end_failed_commit(c: &mut Client) {
    db::end_failed_commit(c);
}

#[derive(Debug, PartialEq, Eq)]
enum Written {
    Stored {
        tid: i32,
        pid: i32,
    },
    Failed(u16, &'static str),
    /// No writer connection was obtained and no statement was sent.
    NotStarted,
    /// The transaction was begun and PostgreSQL refused a statement of it
    /// before any commit was asked for: nothing is stored.
    Refused(&'static str),
}

/// What follows a stored comment, best effort and never a condition of the
/// reply, as in Node; the same for a member's comment and a first contact's.
fn after_stored(
    background: &Arc<Background>,
    email: Option<Arc<email::Mailer>>,
    zid: i32,
    uid: i32,
) {
    // Best effort, as in Node: none is a condition of the reply. In
    // a strict conversation Node emails the moderators in place of
    // the notification task; the email is scheduled here, once, and
    // never waited for (`email::Mailer::schedule`).
    let follow = email::after_store(email.is_some());
    if follow.notification_task {
        background.schedule(move |c| {
            c.execute(
                "insert into notification_tasks (zid) values ($1)
                         on conflict (zid) do update set modified = now_as_millis()",
                &[&zid],
            )?;
            Ok(())
        });
    }
    background.schedule(move |c| {
        c.execute(
            "update participants set last_interaction = now_as_millis(), nsli = 0
                     where zid = $1 and uid = $2",
            &[&zid, &uid],
        )?;
        Ok(())
    });
    if let Some(mailer) = email.filter(|_| follow.moderator_email) {
        mailer.schedule(zid);
    }
}

async fn dispatch(
    pool: Arc<db::Pool>,
    background: Arc<Background>,
    email: Option<Arc<email::Mailer>>,
    writable: Writable,
    budget: Duration,
    _active: ActiveDispatch,
) -> Written {
    let started = Arc::new(AtomicBool::new(false));
    let entered = started.clone();
    let (zid, pid, uid) = {
        let row = writable.row();
        (row.zid, row.pid, row.uid)
    };
    let result = pool
        .with_writer_transaction(None, TRANSACTION_BOUNDS, move |tx| {
            entered.store(true, Ordering::SeqCst);
            Ok(match store_in_transaction(tx, &writable, budget) {
                Stored::Tid(tid) => db::WriterTx::Commit(Stored::Tid(tid)),
                other => db::WriterTx::Abort(other),
            })
        })
        .await;
    match result {
        Ok(Stored::Tid(tid)) => {
            after_stored(&background, email, zid, uid);
            Written::Stored { tid, pid }
        }
        Ok(Stored::Failed(status, code)) => Written::Failed(status, code),
        Ok(Stored::Refused(reason)) => Written::Refused(reason),
        // The pool gave no connection in time, or could not open one: the
        // work never ran, so Node can still be asked.
        Err(_) if !started.load(Ordering::SeqCst) => Written::NotStarted,
        // The work ran and did not report (it panicked): unknown.
        Err(_) => Written::Failed(500, "polis_err_post_comment"),
    }
}

pub(crate) async fn handle(app: &App, req: &Request, res: Res) -> Outgoing {
    // A process holds one mode. Observe is checked first, so a copy can never
    // reach the live handler's dispatch.
    if let Some(observer) = &app.post_comments_observe {
        return observe::handle(observer, req, res).await;
    }
    let Some(writer) = &app.post_comments else {
        return route::bad_gateway();
    };
    let hand_back = |reason: &'static str| {
        writer.count(reason);
        route::bad_gateway()
    };
    let prepared = match prepare(writer.admission(), req).await {
        Ok(prepared) => prepared,
        Err(refused) => {
            // Node's refusal before it writes anything (identity switches).
            if let Some((status, code)) = refused.answer {
                return route::fail_json(req, res, status, Js::Str(code.into()));
            }
            return hand_back(refused.reason);
        }
    };
    // With the email switch a strict conversation's comment is written too,
    // and only a strict conversation's comment takes the mailer.
    let person = prepared.person;
    let admission = prepared.admission;
    let strict = prepared.decision.strict;
    let live = if writer.email.is_some() {
        prepared.decision.live_emailing()
    } else {
        prepared.decision.live()
    };
    let writable = match live {
        // A first contact's duplicate: Node creates the person before it
        // answers 409, so that stays Node's.
        Live::Answer(409, _) if person.is_some() => return hand_back("first_contact_duplicate"),
        Live::Answer(status, code) => {
            return route::fail_json(req, res, status, Js::Str(code.into()));
        }
        Live::HandBack(reason) => return hand_back(reason),
        Live::Write(writable) => writable,
    };
    // Once the process is stopping nothing more is dispatched
    // (`crate::shutdown`): this comment is handed back.
    let Some(active) = ActiveDispatch::begin() else {
        return hand_back("stopping");
    };
    if let Some(person) = person {
        let Some(first) = writer.first_contact.clone() else {
            return hand_back("no_token");
        };
        return serve_first_contact(
            req, res, writer, first, person, writable, strict, active, admission,
        )
        .await;
    }
    // The task owns the write through completion: a caller that disconnects
    // or a reply deadline cannot cancel it. After this line a hand-back is
    // possible only when the task itself reports that nothing was sent, or
    // that PostgreSQL refused the transaction before any commit was asked.
    let task = tokio::spawn(dispatch(
        writer.pool.clone(),
        writer.background.clone(),
        writer.email.clone().filter(|_| strict),
        writable,
        writer.budget,
        active,
    ));
    match tokio::time::timeout(writer.reply_deadline(), task).await {
        Ok(Ok(Written::Stored { tid, pid })) => {
            match serde_json::to_string(&contract::Success {
                tid,
                current_pid: pid,
                auth: None,
            }) {
                Ok(body) => route::json_text(req, res, 200, body),
                Err(_) => route::fail_json(req, res, 500, Js::Str("polis_err_post_comment".into())),
            }
        }
        Ok(Ok(Written::Failed(status, code))) => {
            route::fail_json(req, res, status, Js::Str(code.into()))
        }
        Ok(Ok(Written::NotStarted)) => hand_back("writer_unavailable"),
        Ok(Ok(Written::Refused(reason))) => {
            writer.count(reason);
            let mut out = route::bad_gateway();
            out.headers.push((DISPATCH.into(), "refused".into()));
            out
        }
        // The reply deadline passed, or the task died: the comment may or may
        // not be stored. Never a hand-back.
        _ => {
            UNKNOWN.fetch_add(1, Ordering::Relaxed);
            route::fail_json(req, res, 500, Js::Str("polis_err_post_comment".into()))
        }
    }
}

/// A first comment's wait once admission has taken `admission`: the whole
/// `wait` when admission ended inside `ADMISSION_DEADLINE`, and shorter by
/// whatever admission took beyond it (the wait switch allows more).
pub(crate) fn first_contact_wait_after(wait: Duration, admission: Duration) -> Duration {
    wait.saturating_sub(admission.saturating_sub(ADMISSION_DEADLINE))
}

/// A first contact's reply. Nothing is written before its dispatch. The
/// worker claims its COMMIT as the last step inside the transaction
/// (`first_contact_claim::Claim`). Until the wait left after admission expires,
/// the request answers from the worker's outcome. Past it, the request hands
/// the comment back only if it abandons it before the worker's claim, and the
/// worker then rolls back whenever it gets there; otherwise it waits for the
/// worker's outcome, which the transaction's bounds and the first contact's
/// connections (`post_votes::first_contact_connector`) bound. A COMMIT
/// whose acknowledgement was lost gets the vote writer's second look
/// (`txid_status`), asked again until the reply window ends: committed, it
/// is answered 200 with the comment's number and the person's token;
/// aborted, nothing was stored, and it is handed back marked
/// (`first_contact_refused`), for Node to store once while Node exists;
/// still unresolved at the end of the window, Node's answer to a comment it
/// failed to write (`failed_write`), logged and counted, and never handed to
/// Node, which could store the person a second time.
#[allow(clippy::too_many_arguments)]
async fn serve_first_contact(
    req: &Request,
    res: Res,
    writer: &Writer,
    first: FirstContact,
    person: NewPerson,
    writable: Writable,
    strict: bool,
    active: ActiveDispatch,
    admission: Duration,
) -> Outgoing {
    // Where the person came from, as Node's participant middleware records
    // it for every participant it creates: a new person and a stale token's
    // new participant alike.
    let info = post_votes::ExtendedInfo::of(req);
    let zid = writable.row().zid;
    let claim = Arc::new(Claim::default());
    #[cfg(all(test, feature = "db-tests"))]
    let fault = first_contact_fault(req);
    #[cfg(all(test, feature = "db-tests"))]
    let wait = fault.wait();
    #[cfg(not(all(test, feature = "db-tests")))]
    let wait = post_votes::FIRST_CONTACT_WAIT;
    // A slower admission (the wait switch's) shortens the wait by as much, as
    // a first vote's does (`post_votes::first_contact_wait_until`): a first
    // comment's worst case is the same with the wait switch on or off.
    let wait = first_contact_wait_after(wait, admission);
    // When a claimed COMMIT's answer is decided: the vote writer's window.
    let look_until = post_votes::look_until(tokio::time::Instant::now() + wait);
    // A test's look ends sooner, as the vote writer's does.
    #[cfg(all(test, feature = "db-tests"))]
    let look_until = look_until.min(tokio::time::Instant::now() + FAULT_LOOK);
    // The second look reads on the first contact's look pool, never on
    // `writer.reads`, which admits every comment.
    let looks = first.looks.clone();
    let mut task = tokio::spawn(dispatch_first_contact(
        first,
        writer.admins.clone(),
        writer.background.clone(),
        looks,
        writer.email.clone().filter(|_| strict),
        writable,
        person,
        info,
        claim.clone(),
        look_until,
        active,
        #[cfg(all(test, feature = "db-tests"))]
        fault,
    ));
    let joined = match tokio::time::timeout(wait, &mut task).await {
        Ok(joined) => joined,
        Err(_) => {
            if claim.abandon() {
                // Nothing of this comment can commit any more: Node may
                // write it.
                FIRST_CONTACT_ABANDONED.fetch_add(1, Ordering::Relaxed);
                writer.count(FIRST_CONTACT_ABANDONED_REASON);
                return first_contact_refused();
            }
            // The worker claimed its COMMIT: only its outcome answers,
            // however long the worker takes to write it.
            task.await
        }
    };
    // A worker that ended without reporting: nothing written if it never
    // claimed its COMMIT, unresolved if it did.
    let written = joined.unwrap_or_else(|_| {
        if claim.abandon() {
            FirstWritten::Back("first_contact_unavailable")
        } else {
            FirstWritten::Unresolved {
                transaction: None,
                status: "worker_ended",
            }
        }
    });
    match written {
        FirstWritten::Stored { tid, pid, auth } => {
            match serde_json::to_string(&contract::Success {
                tid,
                current_pid: pid,
                auth,
            }) {
                Ok(body) => route::json_text(req, res, 200, body),
                Err(_) => route::fail_json(req, res, 500, Js::Str("polis_err_post_comment".into())),
            }
        }
        // Claimed, and the database reports the COMMIT aborted: nothing was
        // stored, so it is handed back, marked, and Node stores it once
        // while Node exists.
        FirstWritten::Back(FIRST_CONTACT_COMMIT_ABORTED) => {
            writer.count(FIRST_CONTACT_COMMIT_ABORTED);
            first_contact_refused()
        }
        FirstWritten::Back(reason) => {
            writer.count(reason);
            first_contact_refused()
        }
        FirstWritten::NotStarted => {
            writer.count("first_contact_unavailable");
            route::bad_gateway()
        }
        FirstWritten::Unresolved {
            transaction,
            status,
        } => {
            first_contact_commit_unresolved(zid, transaction, status);
            writer.count("first_contact_commit_unresolved");
            failed_write(req, res)
        }
    }
}

/// A claimed first contact's COMMIT the database reports aborted.
const FIRST_CONTACT_COMMIT_ABORTED: &str = "first_contact_commit_aborted";

/// Node's answer to a comment it failed to write (`handle_POST_comments`:
/// the generic 500 `polis_err_post_comment`), unmarked. A first contact
/// whose worker claimed its COMMIT gets it when the COMMIT cannot be told:
/// the write has begun, so it is never handed to Node.
fn failed_write(req: &Request, res: Res) -> Outgoing {
    route::fail_json(req, res, 500, Js::Str("polis_err_post_comment".into()))
}

/// A first contact handed back with nothing written, marked so.
fn first_contact_refused() -> Outgoing {
    let mut out = route::bad_gateway();
    out.headers.push((DISPATCH.into(), "refused".into()));
    out
}

/// What a first contact's dispatch did.
enum FirstWritten {
    Stored {
        tid: i32,
        pid: i32,
        auth: Option<contract::Auth>,
    },
    /// Nothing is stored: the transaction rolled back before COMMIT, or the
    /// second look found it aborted.
    Back(&'static str),
    /// No connection was obtained and no statement was sent.
    NotStarted,
    /// A COMMIT whose outcome cannot be told: the second look could not
    /// decide, or the worker ended after it claimed its COMMIT. Never handed
    /// back: answered with Node's error for a failed write (`failed_write`,
    /// a 500), because the comment and its author may exist.
    Unresolved {
        transaction: Option<i64>,
        status: &'static str,
    },
}

/// What a first contact's transaction did.
enum Created {
    Stored {
        tid: i32,
        uid: Uid,
        pid: polis_auth::Pid,
        code: String,
    },
    Back(&'static str),
    /// The COMMIT's acknowledgement was lost. `staged` is what the
    /// transaction would have stored: the comment's number and its author.
    CommitUnknown {
        transaction: i64,
        staged: Option<(i32, Uid, polis_auth::Pid)>,
        code: String,
    },
}

/// A first contact, on the first contact's own pool (never the comment
/// insert's or the vote writer's), then what follows a stored comment, where
/// the person came from, and the person's token, signed after the COMMIT
/// with the vote writer's signer (`post_votes::issue`). A lost COMMIT
/// acknowledgement is asked about with the vote writer's second look
/// (`post_votes::look_at_commit`) on the first contact's look pool
/// (`FirstContact::looks`, `post_votes::commit_look_limits`): never the
/// first contact's write pool, whose connection failed, and never the comment
/// writer's read pool, which admits every comment. Only after a lost
/// acknowledgement, asking again until `look_until` (the vote writer's
/// window, `post_votes::look_until`).
#[allow(clippy::too_many_arguments)]
async fn dispatch_first_contact(
    first: FirstContact,
    admins: Vec<i32>,
    background: Arc<Background>,
    status_reads: Arc<db::Pool>,
    email: Option<Arc<email::Mailer>>,
    writable: Writable,
    person: NewPerson,
    info: Option<post_votes::ExtendedInfo>,
    claim: Arc<Claim>,
    look_until: tokio::time::Instant,
    _active: ActiveDispatch,
    #[cfg(all(test, feature = "db-tests"))] fault: FirstContactFault,
) -> FirstWritten {
    let account = match person {
        NewPerson::Anonymous => None,
        NewPerson::Rejoin(uid) => Some(uid),
    };
    let zid = writable.row().zid;
    #[cfg(all(test, feature = "db-tests"))]
    if fault == FirstContactFault::HoldBeforeStart {
        tokio::time::sleep(FAULT_HOLD).await;
    }
    let started = Arc::new(AtomicBool::new(false));
    let entered = started.clone();
    let worker_claim = claim.clone();
    let result = first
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
                entered.store(true, Ordering::SeqCst);
                Ok(create(
                    c,
                    code,
                    &admins,
                    &writable,
                    account,
                    &worker_claim,
                    #[cfg(all(test, feature = "db-tests"))]
                    fault,
                ))
            },
        )
        .await;
    let (tid, uid, pid, code) = match result {
        Ok(Created::Stored {
            tid,
            uid,
            pid,
            code,
        }) => (tid, uid, pid, code),
        Ok(Created::Back(reason)) => return FirstWritten::Back(reason),
        Ok(Created::CommitUnknown {
            transaction,
            staged,
            code,
        }) => {
            match post_votes::look_at_commit(Some(&status_reads), transaction, look_until).await {
                post_votes::SecondLook::Committed => match staged {
                    Some((tid, uid, pid)) => {
                        first_contact_commit_confirmed(zid, transaction);
                        (tid, uid, pid, code)
                    }
                    None => {
                        return FirstWritten::Unresolved {
                            transaction: Some(transaction),
                            status: "unstaged",
                        };
                    }
                },
                post_votes::SecondLook::Aborted => {
                    return FirstWritten::Back(FIRST_CONTACT_COMMIT_ABORTED);
                }
                post_votes::SecondLook::Unresolved(status) => {
                    return FirstWritten::Unresolved {
                        transaction: Some(transaction),
                        status,
                    };
                }
            }
        }
        // The pool's wait ended with no connection: the closure never ran,
        // and abandoning the claim makes sure it never commits if it does.
        Err(_) if !started.load(Ordering::SeqCst) => {
            return if claim.abandon() {
                FirstWritten::NotStarted
            } else {
                FirstWritten::Unresolved {
                    transaction: None,
                    status: "worker_ended",
                }
            };
        }
        Err(_) => {
            return if claim.abandon() {
                FirstWritten::Back("first_contact_unavailable")
            } else {
                FirstWritten::Unresolved {
                    transaction: None,
                    status: "worker_ended",
                }
            };
        }
    };
    after_stored(&background, email, zid, uid.0);
    if let Some(info) = info {
        let modified = crate::clock::now_ms() as i64;
        background.schedule(move |c| {
            post_votes::write_extended_info(
                c,
                zid,
                uid.0,
                &info,
                modified,
                "post_comments_first_contact_extended_info_not_sent",
            )
        });
    }
    let auth = post_votes::issue(&first, uid, pid, &code, None)
        .await
        .map(|auth| contract::Auth {
            token: auth.token,
            token_type: auth.token_type,
            expires_in: auth.expires_in,
        });
    FirstWritten::Stored {
        tid,
        pid: pid.0 as i32,
        auth,
    }
}

/// The first contact's one transaction (`polis_auth::admission::admit_then`): the
/// user (for a request with no token), the participant's extended row and the
/// participant under the participant-number lock, then the comment and its
/// author's vote, then the transaction id, then the claim (`Claim::commit`,
/// `admit_then_claimed`'s last hook), then COMMIT, the only statement after
/// the claim. All are
/// committed or none is. The code the token names is the one Node signs with,
/// read first, as the vote writer reads it.
fn create(
    c: &mut Client,
    code: Option<String>,
    admins: &[i32],
    writable: &Writable,
    account: Option<Uid>,
    claim: &Claim,
    #[cfg(all(test, feature = "db-tests"))] fault: FirstContactFault,
) -> Created {
    let zid = writable.row().zid;
    let Some(code) = code else {
        return Created::Back("first_contact_no_code");
    };
    let admin_uids: Vec<Uid> = admins.iter().copied().map(Uid).collect();
    let mut staged = None;
    #[cfg(all(test, feature = "db-tests"))]
    let mut lost: Option<i64> = None;
    let outcome = join::admit_then_claimed(
        c,
        &join::Request {
            zid: Zid(zid),
            identity: account.map_or(join::Identity::Anonymous, join::Identity::Account),
            entry: join::Entry::Participation {
                create_if_missing: true,
            },
            admin_uids: &admin_uids,
            x_name: None,
            x_email: None,
            x_profile_image_url: None,
        },
        &post_votes::FIRST_CONTACT_BOUNDS,
        |tx, person| {
            if !post_votes::created_by_this_request(person, account) {
                return Err("first_contact_not_created");
            }
            let authored = writable.authored(person.pid.0 as i32, person.uid.0);
            let tid = insert(tx, &authored).map_err(|_| "first_contact_insert_refused")?;
            if let Some(choice) = authored.row().vote {
                author_vote(tx, &authored, tid, choice).map_err(|error| {
                    if error.is::<ClosedBeforeVote>() {
                        "closed_before_vote"
                    } else {
                        "first_contact_vote_refused"
                    }
                })?;
            }
            staged = Some((tid, person.uid, person.pid));
            #[cfg(all(test, feature = "db-tests"))]
            if fault.loses_acknowledgement() {
                lost = tx
                    .query_one("select txid_current()", &[])
                    .ok()
                    .map(|row| row.get::<_, i64>(0));
            }
            Ok(tid)
        },
        |_| {
            // The last thing before COMMIT, after the transaction id is read:
            // the worker claims it, or rolls back because the request
            // abandoned the comment. Once claimed, COMMIT is the only
            // statement left, so the request's wait from here is one round
            // trip and the second look.
            if !claim.commit() {
                return Err(FIRST_CONTACT_ABANDONED_REASON);
            }
            #[cfg(all(test, feature = "db-tests"))]
            if fault.loses_acknowledgement() && fault.rolls_back() {
                return Err("first_contact_test_rollback");
            }
            #[cfg(all(test, feature = "db-tests"))]
            if fault == FirstContactFault::HoldAfterClaim {
                std::thread::sleep(FAULT_HOLD);
            }
            Ok(())
        },
    );
    // A test loses the acknowledgement of what really happened.
    #[cfg(all(test, feature = "db-tests"))]
    let outcome = match (lost, outcome) {
        (Some(transaction), Ok(_) | Err(join::ThenError::Callback(_))) => {
            Err(join::ThenError::CommitUnknown {
                transaction: fault.reported(transaction),
            })
        }
        (_, outcome) => outcome,
    };
    match outcome {
        Ok(join::Then::Created {
            admitted,
            value: tid,
        }) => Created::Stored {
            tid,
            uid: admitted.uid,
            pid: admitted.pid,
            code,
        },
        // An existing participant: nothing was written.
        Ok(join::Then::NotCreated(_)) => Created::Back("first_contact_not_created"),
        Err(join::ThenError::Refused(_)) => Created::Back("first_contact_refused"),
        // A lock wait, a statement or the transaction past its bound, or a
        // dropped connection: rolled back.
        Err(join::ThenError::Unavailable) => Created::Back("first_contact_unavailable"),
        // The comment's or the vote's statements failed, or the request
        // abandoned the comment before the claim: the person rolled back
        // with them.
        Err(join::ThenError::Callback(reason)) => Created::Back(reason),
        Err(join::ThenError::CommitUnknown { transaction }) => {
            let count = FIRST_CONTACT_UNKNOWN.fetch_add(1, Ordering::Relaxed) + 1;
            eprintln!(
                "{{\"event\":\"post_comments_first_contact_commit_unknown\",\"zid\":{zid},\"transaction\":{transaction},\"count\":{count}}}"
            );
            Created::CommitUnknown {
                transaction,
                staged,
                code,
            }
        }
    }
}

/// The request's wait ran out before the worker claimed its COMMIT: the
/// request abandoned the comment, and the worker rolls back whenever it gets
/// there. Nothing was written, or ever will be.
const FIRST_CONTACT_ABANDONED_REASON: &str = "first_contact_abandoned";
static FIRST_CONTACT_ABANDONED: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_CONFIRMED: AtomicU64 = AtomicU64::new(0);
static FIRST_CONTACT_UNRESOLVED: AtomicU64 = AtomicU64::new(0);

/// A lost acknowledgement the second look found committed: answered with the
/// comment's number and the person's token. A line and a count (`/health`),
/// with the conversation and the transaction's id only.
fn first_contact_commit_confirmed(zid: i32, transaction: i64) {
    let count = FIRST_CONTACT_CONFIRMED.fetch_add(1, Ordering::Relaxed) + 1;
    eprintln!(
        "{{\"event\":\"post_comments_first_contact_commit_confirmed\",\"zid\":{zid},\"transaction\":{transaction},\"count\":{count}}}"
    );
}

/// A COMMIT whose outcome cannot be told, handed back: a line and a count
/// (`/health`), with the conversation, the transaction's id when there is one
/// and what was found.
fn first_contact_commit_unresolved(zid: i32, transaction: Option<i64>, status: &'static str) {
    let count = FIRST_CONTACT_UNRESOLVED.fetch_add(1, Ordering::Relaxed) + 1;
    let transaction = transaction.map_or("null".to_owned(), |t| t.to_string());
    eprintln!(
        "{{\"event\":\"post_comments_first_contact_commit_unresolved\",\"zid\":{zid},\"transaction\":{transaction},\"status\":\"{status}\",\"count\":{count}}}"
    );
}

/// The first contact's counters, as `/health` reports them: abandoned, lost
/// acknowledgements, confirmed, unresolved.
#[cfg(all(test, feature = "db-tests"))]
pub(crate) fn first_contact_counts() -> [u64; 4] {
    [
        &FIRST_CONTACT_ABANDONED,
        &FIRST_CONTACT_UNKNOWN,
        &FIRST_CONTACT_CONFIRMED,
        &FIRST_CONTACT_UNRESOLVED,
    ]
    .map(|counter| counter.load(Ordering::Relaxed))
}

/// A fault a test asks for on one request, by a header only test builds read.
#[cfg(all(test, feature = "db-tests"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FirstContactFault {
    None,
    /// The worker starts after the request's (shortened) wait.
    HoldBeforeStart,
    /// The worker holds after its claim, past the request's (shortened) wait.
    HoldAfterClaim,
    /// The COMMIT happens; its acknowledgement is lost.
    LoseAckCommitted,
    /// The transaction rolls back; the acknowledgement of its COMMIT is lost.
    LoseAckAborted,
    /// The transaction rolls back; the second look is asked about an id it
    /// cannot answer for.
    LoseAckUnresolved,
}

#[cfg(all(test, feature = "db-tests"))]
pub(crate) const FIRST_CONTACT_FAULT_HEADER: &str = "x-test-first-contact-fault";
#[cfg(all(test, feature = "db-tests"))]
const FAULT_WAIT: Duration = Duration::from_millis(300);
#[cfg(all(test, feature = "db-tests"))]
const FAULT_HOLD: Duration = Duration::from_millis(700);

/// How long a test's second look asks.
#[cfg(all(test, feature = "db-tests"))]
const FAULT_LOOK: Duration = Duration::from_millis(300);

#[cfg(all(test, feature = "db-tests"))]
impl FirstContactFault {
    fn wait(self) -> Duration {
        match self {
            Self::HoldBeforeStart | Self::HoldAfterClaim => FAULT_WAIT,
            _ => post_votes::FIRST_CONTACT_WAIT,
        }
    }

    fn loses_acknowledgement(self) -> bool {
        matches!(
            self,
            Self::LoseAckCommitted | Self::LoseAckAborted | Self::LoseAckUnresolved
        )
    }

    fn rolls_back(self) -> bool {
        matches!(self, Self::LoseAckAborted | Self::LoseAckUnresolved)
    }

    fn reported(self, transaction: i64) -> i64 {
        if self == Self::LoseAckUnresolved {
            transaction + 1_000_000_000
        } else {
            transaction
        }
    }
}

#[cfg(all(test, feature = "db-tests"))]
fn first_contact_fault(req: &Request) -> FirstContactFault {
    let value = req
        .headers
        .get(FIRST_CONTACT_FAULT_HEADER)
        .map(|value| value.to_string());
    match value.as_deref() {
        Some("hold_before_start") => FirstContactFault::HoldBeforeStart,
        Some("hold_after_claim") => FirstContactFault::HoldAfterClaim,
        Some("lose_ack_committed") => FirstContactFault::LoseAckCommitted,
        Some("lose_ack_aborted") => FirstContactFault::LoseAckAborted,
        Some("lose_ack_unresolved") => FirstContactFault::LoseAckUnresolved,
        _ => FirstContactFault::None,
    }
}

static FIRST_CONTACT_UNKNOWN: AtomicU64 = AtomicU64::new(0);

/// The notification task and the author's last interaction, off the reply's
/// path. One bound covers running work and work waiting for the two
/// connections; beyond it the work is dropped and counted, never queued.
struct Background {
    pool: Arc<db::Pool>,
    admitted: Arc<tokio::sync::Semaphore>,
    dropped: AtomicU64,
}

impl Background {
    fn new(pool: Arc<db::Pool>) -> Arc<Self> {
        Arc::new(Self {
            pool,
            admitted: Arc::new(tokio::sync::Semaphore::new(BACKGROUND_MAX_PENDING)),
            dropped: AtomicU64::new(0),
        })
    }

    fn schedule<F>(self: &Arc<Self>, work: F) -> bool
    where
        F: FnOnce(&mut Client) -> Result<()> + Send + 'static,
    {
        let Ok(permit) = self.admitted.clone().try_acquire_owned() else {
            self.record_drop();
            return false;
        };
        let lane = self.clone();
        tokio::spawn(async move {
            // The permit stays with the blocking operation until it ends,
            // even if this future is dropped. A pool timeout drops the
            // closure and its permit without running the work.
            let result = lane
                .pool
                .with(move |c| {
                    let _permit = permit;
                    work(c)
                })
                .await;
            if result.is_err() {
                lane.record_drop();
            }
        });
        true
    }

    fn record_drop(&self) {
        let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        // Exponentially, so overload cannot become an unbounded log stream.
        if dropped.is_power_of_two() {
            eprintln!("{{\"event\":\"comment_notification_dropped\",\"count\":{dropped}}}");
        }
    }
}

static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
struct ActiveDispatch {
    _dispatched: crate::shutdown::Dispatched,
}
impl ActiveDispatch {
    /// None once the process is stopping: the comment is not dispatched.
    fn begin() -> Option<Self> {
        let dispatched = crate::shutdown::Dispatched::begin()?;
        IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        Some(Self {
            _dispatched: dispatched,
        })
    }
}
impl Drop for ActiveDispatch {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}
static SERVED: AtomicU64 = AtomicU64::new(0);
static HANDED_BACK: AtomicU64 = AtomicU64::new(0);
static UNKNOWN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn observe(out: &Outgoing) {
    let (counter, event) = if out.status == 502 {
        (&HANDED_BACK, "post_comments_handed_back")
    } else {
        (&SERVED, "post_comments_served")
    };
    let count = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if count.is_power_of_two() {
        eprintln!("{{\"event\":\"{event}\",\"count\":{count}}}");
    }
}

/// Notification work the live handler has queued and not finished: what
/// `/health` reports and what a stop waits for.
pub(crate) fn notifications_in_flight(app: &App) -> usize {
    app.post_comments.as_ref().map_or(0, |w| {
        BACKGROUND_MAX_PENDING - w.background.admitted.available_permits()
    })
}

pub(crate) fn health(app: &App) -> Js {
    let mut body = js::Obj::new();
    // Enabled means serving participants: the live handler only.
    body.set("enabled", Js::Bool(app.post_comments.is_some()));
    body.set(
        "mode",
        Js::Str(
            if app.post_comments.is_some() {
                "live"
            } else {
                "off"
            }
            .into(),
        ),
    );
    if let Some(writer) = &app.post_comments {
        body.set("conversations", writer.conversations.health());
        classify::health(&mut body);
    }
    // Only with the wait switch on: off, the body is unchanged.
    if app.post_comments.as_ref().is_some_and(|w| w.wait) {
        body.set("wait", Js::Bool(true));
    }
    for (key, value) in [
        ("served", &SERVED),
        ("handedBack", &HANDED_BACK),
        ("unknown", &UNKNOWN),
        ("inFlight", &IN_FLIGHT),
    ] {
        body.set(key, Js::Num(value.load(Ordering::Relaxed) as f64));
    }
    // Only with the first-contact switch on: off, the body is unchanged.
    if app
        .post_comments
        .as_ref()
        .is_some_and(|w| w.first_contact.is_some())
    {
        for (key, value) in [
            ("firstContactAbandoned", &FIRST_CONTACT_ABANDONED),
            ("firstContactCommitUnknown", &FIRST_CONTACT_UNKNOWN),
            ("firstContactCommitConfirmed", &FIRST_CONTACT_CONFIRMED),
            ("firstContactCommitUnresolved", &FIRST_CONTACT_UNRESOLVED),
        ] {
            body.set(key, Js::Num(value.load(Ordering::Relaxed) as f64));
        }
    }
    let background = app.post_comments.as_ref().map(|w| &w.background);
    body.set(
        "notificationsInFlight",
        Js::Num(notifications_in_flight(app) as f64),
    );
    body.set(
        "notificationDropped",
        Js::Num(background.map_or(0, |b| b.dropped.load(Ordering::Relaxed)) as f64),
    );
    let mut reasons = js::Obj::new();
    if let Some(writer) = &app.post_comments {
        for (reason, count) in writer
            .reasons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            reasons.set(reason, Js::Num(*count as f64));
        }
    }
    body.set("handBackReasons", Js::Obj(reasons));
    // Only with the email switch on: off, the body is unchanged.
    if let Some(mailer) = app.post_comments.as_ref().and_then(|w| w.email.as_ref()) {
        body.set("moderationEmail", mailer.health());
    }
    Js::Obj(body)
}

/// The header every hand-back of this handler carries, so that a later
/// gateway can tell it from its own transport 502. `not-started` (nothing was
/// dispatched) and `refused` (the write was dispatched and PostgreSQL refused
/// it, see `refusal`, a first contact was abandoned before its COMMIT, or
/// its claimed COMMIT was reported aborted) mean the comment is not stored
/// and Node may be asked. A first contact whose worker claimed its COMMIT is
/// handed back only when the database reports that COMMIT aborted; one it
/// cannot tell about is answered (`failed_write`). A 502 without it
/// promises nothing.
const DISPATCH: &str = "X-Polis-Comment-Dispatch";

pub(crate) fn mark_handback(out: &mut Outgoing) {
    if !out.headers.iter().any(|(name, _)| name == DISPATCH) {
        out.headers.push((DISPATCH.into(), "not-started".into()));
    }
}

/// Why the route prelude answered a comment without reaching `handle`, in
/// the prelude's own order (`route::serve`): the revocation snapshot, the
/// handler's eligibility, the HTTPS rule and the body checks. Pure: no
/// database work. Observe mode records it when the record has no reason.
pub(crate) fn shape_reason(app: &App, req: &Request) -> Option<&'static str> {
    if let Some(raw) = req.headers.get("authorization")
        && crate::revocation::refusal(app, raw, (crate::clock::now_ms() / 1000.0) as u64).is_some()
    {
        return Some("revoked");
    }
    if let Some(reason) = ineligible(app, req) {
        return Some(reason);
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

/// What a copy says about itself without any database work and whatever its
/// shape: whether its body carries a vote, and whether it carries the seed
/// flag. Never the text, the vote's value, the token or the conversation
/// code. The parsed body is dropped here.
pub(crate) fn copy_facts(req: &Request) -> (bool, bool) {
    let Ok(serde_json::Value::Object(body)) = serde_json::from_slice(&req.body) else {
        return (false, false);
    };
    let present = |key: &str| body.get(key).is_some_and(|value| !value.is_null());
    (present("vote"), present("is_seed"))
}

#[path = "post_comments_email.rs"]
pub(crate) mod email;

#[path = "post_comments_observe.rs"]
pub(crate) mod observe;
pub(crate) use observe::Observer;

#[cfg(test)]
#[path = "post_comments_tests.rs"]
pub(crate) mod tests;
