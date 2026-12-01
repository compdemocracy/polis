//! The two narrative routes the CLI calls (`polis delphi narrative export`
//! and `import`, polis-cli/crates/polis/src/narrative.rs), switched off
//! unless `POLIS_API_DELPHI_NARRATIVE_ROUTES=1`:
//!
//! - `GET /api/v3/delphi/narrative/inputs?conversation_id&report_id[&section]`:
//!   who may ask, then the stored prompt pack of the report, read through
//!   `pd_result_page` and answered in the contract's shape
//!   ([`contract::NarrativeInputs`]). It builds nothing: no pack stored yet is
//!   422 `NARRATIVE_INPUTS_NOT_READY`.
//! - `POST /api/v3/delphi/narrative/results`: the body bounded at 1 MiB before
//!   it is parsed, the typed decode, who may ask, the import's `export_id` and
//!   `input_digest` compared with the stored pack's before anything is
//!   admitted (422 `STALE_NARRATIVE_INPUTS`), then `pd_derived_admit`
//!   (migration 000050) with the contract's specification, which names no
//!   account. The answer is `{job_id, state}`: 202 for a new job, 200 for the
//!   job the same import already made. Until the import's document and
//!   receipt have somewhere to be kept ([`keep_import`]), every import that
//!   passes those checks is refused 503 `NARRATIVE_STORAGE_UNAVAILABLE`
//!   before `pd_derived_admit` runs, so no import is ever answered 202 for a
//!   narrative whose text is kept nowhere.
//!
//! Citations, section membership and the document's limits are not checked
//! here beyond the typed decode: the narrative job's check step does that, on
//! the Delphi box, before anything is published. A request thread never runs
//! it.
//!
//! Who may ask: a signed-in account (an OIDC account token; a participant
//! token is not one), that is on the site's administrator list
//! (`ADMIN_UIDS`, as every Rust route reads it), or that owns the
//! conversation and holds a Polis 2 permission row (`delphi_entitlements`).
//! The owner without the row is 403 `NARRATIVE_NOT_PERMITTED`; anyone else
//! 403 `OWNER_REQUIRED`. No refusal is ever 404, which the CLI reads as a site
//! that does not serve the agent path.
//!
//! The participation path stays clear: the routes read and write on a pool of
//! their own ([`pool_limits`], two connections) on a login of their own
//! (`POLIS_API_NARRATIVE_DATABASE_URL`, the role `polis_narrative_api` of
//! migration 000052), and resolve the signed-in account and the conversation
//! on a second pool of their own ([`auth_pool_limits`], one connection); never
//! a participation pool. At most [`MAX_IN_FLIGHT`] requests are in the route
//! at once; any other, a full pool, a slow database or the [`DEADLINE`] is
//! answered 503 at once, never queued. A request's place is held by each piece
//! of its database and decode work until that piece ends, even when the
//! request has already been answered at the deadline, so the places bound the
//! work and not only the requests; an inputs answer also keeps its place until
//! its bytes are written. No connection is held across anything slow: each
//! pool closure runs only its own short statements, and decoding, building
//! and serializing happen after the connection is back, off the runtime's
//! threads. The inputs answer (up to the contract's bound) is serialized,
//! compressed and given its ETag in that blocking task and sent as prepared
//! bytes ([`route::stored_json`]): no request thread hashes or compresses it.
//! The login is checked at startup ([`Narrative::check_login`]).
//!
//! The private import receipt ([`contract::NarrativeImportReceipt`]): the
//! contract keeps the importing account apart from the specification and
//! leaves where the receipt is stored to the schema; migration 000052 gives it
//! no home and grants the role no table for it, and the import's document
//! (the narrative text the specification names by its digest) has none
//! either. So imports are refused ([`keep_import`]) until a migration gives
//! the receipt and the document a place, written in the same transaction as
//! the admission.
use crate::{
    db, delphi_narrative_exchange as contract,
    http::{Outgoing, Request},
    route::{self, App, Res},
};
use contract::{
    Admission, ExportId, ExportVoteConvention, ImportReply, ImportingAccount, InputSection, JobId,
    JobState, NarrativeImport, NarrativeImportReceipt, NarrativeImportSpec, NarrativeInputs,
    PromptPackSpec, PublicId, Refusal, RefusalCode, ResultSchema, SchemaVersion, SectionName,
    Sha256Hex,
};
use serde::Deserialize;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub use contract::{INPUTS_PATH, RESULTS_PATH};

/// `1` switches both routes on; unset, empty or `0` leaves them off (every
/// request on their paths is handed back to Node). Any other value refuses to
/// start.
pub const SWITCH: &str = "POLIS_API_DELPHI_NARRATIVE_ROUTES";
/// The routes' own login (the role `polis_narrative_api`). Required: the
/// switch refuses to start without it, and never falls back to another login.
pub const DATABASE_URL: &str = "POLIS_API_NARRATIVE_DATABASE_URL";
/// The env the prompt packs are stored and the narrative jobs admitted in.
pub const ENV: &str = "POLIS_API_DELPHI_NARRATIVE_ENV";
/// The login the signed-in account and the conversation are resolved with
/// (Node's tables); Node's read login when unset.
pub const AUTH_DATABASE_URL: &str = "POLIS_API_DELPHI_NARRATIVE_AUTH_DATABASE_URL";
/// The build recorded with each admitted job, when the binary's own
/// `GIT_HASH` is not one (a plain local build): 40 to 64 lowercase hex.
pub const CODE: &str = "POLIS_API_DELPHI_NARRATIVE_CODE";
/// The role the routes' login must act as (migration 000052): checked at
/// startup ([`Narrative::check_login`]).
pub const ROLE: &str = "polis_narrative_api";

/// Requests in the routes at once in the process; any other is answered 503.
pub const MAX_IN_FLIGHT: usize = 2;
/// The whole request, from its place to its answer.
pub const DEADLINE: Duration = Duration::from_millis(3000);
/// What a 503 tells the client to wait, in seconds.
const RETRY_AFTER: &str = "5";
/// The stored bytes one inputs read may carry across the connection: twice
/// the served bound, for the stored form's attribute names and the pack's
/// header repeated on each section. Above it the read answers sizes only.
pub const MAX_STORED_BYTES: i64 = 2 * contract::MAX_INPUTS_BYTES as i64;

/// The routes' pool on their own login: two connections, 50 ms to get one,
/// two seconds a statement (a whole pack's read, or one admission with its
/// advisory locks; the writer session also bounds a lock wait at 100 ms).
pub fn pool_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(2000),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The signed-in account and the conversation: indexed single-row reads.
pub fn auth_pool_limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

pub fn matches(path: &str) -> bool {
    path == INPUTS_PATH || path == RESULTS_PATH
}

/// The routes, when switched on.
pub struct Narrative {
    pub(crate) pool: Arc<db::Pool>,
    pub(crate) auth: Arc<db::Pool>,
    env: String,
    /// The deployed build, recorded with every admitted job (40 to 64 hex).
    code: String,
    state: State,
}

impl Narrative {
    /// The two pools, for the startup inventory.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn startup_pools(&self) -> [&Arc<db::Pool>; 2] {
        [&self.pool, &self.auth]
    }

    pub fn new(pool: Arc<db::Pool>, auth: Arc<db::Pool>, env: String, code: String) -> Self {
        Self {
            pool,
            auth,
            env,
            code,
            state: State::new(MAX_IN_FLIGHT),
        }
    }

    /// Built at startup when the switch is on; `None` when it is off.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        use anyhow::Context;
        let var = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
        // The literal name, as the startup route inventory reads switches.
        match std::env::var("POLIS_API_DELPHI_NARRATIVE_ROUTES")
            .ok()
            .filter(|s| !s.is_empty())
            .as_deref()
        {
            None | Some("0") => return Ok(None),
            Some("1") => {}
            Some(_) => anyhow::bail!("{SWITCH} must be unset, 0 or 1"),
        }
        let dsn = var(DATABASE_URL).with_context(|| {
            format!("{SWITCH}=1 requires {DATABASE_URL}, the narrative routes' own login")
        })?;
        let env = var(ENV).with_context(|| format!("{SWITCH}=1 requires {ENV}"))?;
        contract::Env::new(env.as_str()).map_err(|e| anyhow::anyhow!("{ENV}: {e:?}"))?;
        let auth_dsn = [AUTH_DATABASE_URL, "READ_ONLY_DATABASE_URL", "DATABASE_URL"]
            .iter()
            .find_map(|k| var(k))
            .context("a database for the narrative routes' identity reads is required")?;
        let code = match var(CODE) {
            Some(code) => build_code(&code),
            None => build_code(env!("GIT_HASH")),
        }
        .with_context(|| {
            format!(
                "{SWITCH}=1 requires a build whose GIT_HASH, or {CODE}, is 40 to 64 lowercase hex"
            )
        })?;
        Ok(Some(Self::new(
            db::Pool::writer(
                crate::config::connector_for_dsn(&dsn, "polis-api-delphi-narrative/1")?,
                pool_limits(),
            ),
            db::Pool::new(
                crate::config::connector_for_dsn(&auth_dsn, "polis-api-delphi-narrative-auth/1")?,
                auth_pool_limits(),
            ),
            env,
            code,
        )))
    }

    /// Startup, only with the switch on: the routes' login must act as the
    /// role [`ROLE`] (its `current_user`; a login granted the role gets it
    /// as its session role with `ALTER ROLE <login> SET role = 'polis_narrative_api'`),
    /// so every statement the routes run has that role's grants and none
    /// wider. Another role, or no answer from the database, refuses to start.
    /// The error names the setting, never the login or its connection string.
    pub async fn check_login(&self) -> anyhow::Result<()> {
        let current = self
            .pool
            .with(|c| {
                Ok(c.query_one("SELECT current_user::text", &[])?
                    .try_get::<_, String>(0)?)
            })
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "{SWITCH}=1: the login in {DATABASE_URL} could not be checked at startup"
                )
            })?;
        login_acts_as_role(&current)
    }
}

/// Whether the login's `current_user` is the routes' role ([`ROLE`]).
pub(crate) fn login_acts_as_role(current_user: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        current_user == ROLE,
        "{SWITCH}=1 requires the login in {DATABASE_URL} to act as the role {ROLE} (its current_user); it acts as another role"
    );
    Ok(())
}

/// The deployed build as `pd_derived_admit` records it: 40 to 64 lowercase hex.
pub(crate) fn build_code(raw: &str) -> Option<String> {
    (matches!(raw.len(), 40..=64) && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| raw.to_owned())
}

// --- places --------------------------------------------------------------------

struct Inner {
    places: Arc<Semaphore>,
    busy: AtomicU64,
}

/// The routes' places. Nothing else takes them.
#[derive(Clone)]
pub(crate) struct State(Arc<Inner>);

/// One request's place. Each piece of the request's database and decode work
/// holds a clone until that piece ends, so a request answered at the
/// [`DEADLINE`] while its work still runs does not free the place early, and
/// [`MAX_IN_FLIGHT`] bounds the work, not only the requests. An inputs answer
/// keeps it until its bytes are written. (The identity reads in
/// [`signed_in`] run on the one-connection identity pool, bounded by its
/// 100 ms statement bound.)
#[derive(Clone)]
struct Place(#[allow(dead_code)] Arc<OwnedSemaphorePermit>);

impl State {
    pub(crate) fn new(places: usize) -> Self {
        Self(Arc::new(Inner {
            places: Arc::new(Semaphore::new(places)),
            busy: AtomicU64::new(0),
        }))
    }
    /// A place, or none: never a wait.
    fn admit(&self) -> Option<Place> {
        match self.0.places.clone().try_acquire_owned() {
            Ok(permit) => Some(Place(Arc::new(permit))),
            Err(_) => {
                self.0.busy.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn busy(&self) -> u64 {
        self.0.busy.load(Ordering::Relaxed)
    }
}

// --- who may ask -----------------------------------------------------------------

/// The authority rule for the two routes: an administrator on any
/// conversation; the owner with a Polis 2 permission row; the owner without
/// one is told so; anyone else is not the owner.
pub(crate) fn decide(admin: bool, owner: bool, permitted: bool) -> Result<(), Refusal> {
    match (admin, owner, permitted) {
        (true, _, _) | (false, true, true) => Ok(()),
        (false, true, false) => Err(Refusal::permission_required()),
        (false, false, _) => Err(owner_required()),
    }
}

fn owner_required() -> Refusal {
    Refusal::new(
        RefusalCode::OwnerRequired,
        "Only the conversation's owner, or a site administrator, may export narrative inputs or import narratives. Nothing was changed.",
    )
}

fn auth_required() -> Refusal {
    Refusal::new(
        RefusalCode::AuthRequired,
        "Sign in to export narrative inputs or import narratives.",
    )
}

fn report_not_found() -> Refusal {
    Refusal::new(
        RefusalCode::ReportNotFound,
        "No such report in this conversation.",
    )
}

fn unavailable(inputs: bool) -> Refusal {
    if inputs {
        Refusal::new(
            RefusalCode::InputsUnavailable,
            "Narrative inputs cannot be read right now; try again shortly.",
        )
    } else {
        Refusal::new(
            RefusalCode::StorageUnavailable,
            "The import could not be confirmed right now; nothing is lost by trying the same import again.",
        )
    }
}

fn not_ready() -> Refusal {
    Refusal::new(
        RefusalCode::InputsNotReady,
        "This report has no sealed prompt pack yet, so there are no narrative inputs to export. Nothing was changed.",
    )
}

fn stale() -> Refusal {
    Refusal::new(
        RefusalCode::StaleInputs,
        "These inputs are not the report's sealed prompt pack (export_id or input_digest differs). Nothing was imported.",
    )
}

fn storage_missing() -> Refusal {
    Refusal::new(
        RefusalCode::StorageUnavailable,
        "This site cannot keep imported narratives yet. Nothing was imported and no job was started.",
    )
}

/// Where an admitted import is kept: its document (the narrative text the
/// specification names only by its digest) and its private receipt (the
/// import's key and the importing account, [`NarrativeImportReceipt`]). The
/// migration that gives them a table and grants it to [`ROLE`] (000053) is
/// not merged, so there is nowhere yet: admitting an import now would answer
/// 202 for a narrative whose text is kept nowhere and a job that could never
/// run. So every import is refused here, 503 `NARRATIVE_STORAGE_UNAVAILABLE`,
/// after who may ask and the digest check, before `pd_derived_admit`.
///
/// When 000053 lands, this refusal goes and the write takes its place: the
/// receipt row and the document are inserted in the admission's own
/// transaction (marked in [`serve_results`]), so an admission never exists
/// without its document, nor a document without its admission. The unit test
/// `an_import_is_refused_until_its_storage_exists` marks this place; it
/// becomes the database test of that transaction.
fn keep_import() -> Result<(), Refusal> {
    Err(storage_missing())
}

/// The statements the routes run on their own login, each within the role's
/// grants (migration 000052): `conversations` (zid, owner) by primary key.
pub(crate) const OWNER_SQL: &str = "SELECT owner FROM public.conversations WHERE zid=$1";
/// `delphi_entitlements` (uid) only.
pub(crate) const PERMITTED_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM public.delphi_entitlements WHERE uid=$1)";
/// `delphi_jobs` (env, job_id, zid, status, output_manifest_digest) only: the
/// pack job is sealed when it succeeded with a manifest digest.
pub(crate) const SEALED_SQL: &str = "SELECT status='succeeded' AND output_manifest_digest IS NOT NULL FROM public.delphi_jobs WHERE job_id=$1::text::uuid AND zid=$2 AND env=$3";
/// The report's newest stored pack (the one published at the highest
/// generation), its sections in key order: `$1` env, `$2` zid, `$3` report,
/// `$4` a section or NULL, `$5` the bound on stored bytes carried across.
/// One row always: the pack's job and how many sections and stored bytes
/// were picked, and the sections only within the bounds.
pub(crate) const PACK_SQL: &str = "WITH page AS MATERIALIZED (SELECT scope_key, generation, item, ordinality FROM public.pd_result_page($1, ARRAY[$2]::integer[], NULL, 'Delphi_NarrativePromptPack', NULL, NULL, NULL, NULL, false, NULL) WITH ORDINALITY WHERE item->'report_id'->>'S'=$3), chosen AS (SELECT scope_key, item->'pack_job_id'->>'S' AS job FROM page ORDER BY generation DESC, scope_key DESC LIMIT 1), picked AS (SELECT p.item, p.ordinality, octet_length(p.item::text)::bigint AS bytes FROM page p JOIN chosen c ON c.scope_key=p.scope_key WHERE $4::text IS NULL OR p.item->'section'->>'S'=$4), sized AS (SELECT count(*) AS n, COALESCE(sum(bytes),0)::bigint AS total FROM picked) SELECT (SELECT job FROM chosen), s.n, s.total, CASE WHEN s.n BETWEEN 1 AND 99 AND s.total <= $5 THEN (SELECT array_agg(item->'pack'->>'S' ORDER BY ordinality) FROM picked) END FROM sized s";
/// The stored pack section of the report whose export is `$4`, newest first:
/// `$1` env, `$2` zid, `$3` report. Its job, and one section's stored pack.
///
/// Any export of the report that is still stored and sealed is accepted, not
/// only the newest pack's. That is intended and stays: an import written from
/// an older prompt pack of the same report is admitted, so that narratives
/// written from different prompt packs can be compared side by side. The
/// staleness check is the import's `export_id` and `input_digest` against the
/// pack it names ([`check_digest`]), not against the newest pack.
pub(crate) const EXPORT_SQL: &str = "SELECT item->'pack_job_id'->>'S', item->'pack'->>'S' FROM public.pd_result_page($1, ARRAY[$2]::integer[], NULL, 'Delphi_NarrativePromptPack', NULL, NULL, NULL, NULL, false, NULL) WHERE item->'report_id'->>'S'=$3 AND item->'export_id'->>'S'=$4 ORDER BY generation DESC, scope_key DESC LIMIT 1";
/// `pd_derived_admit` (migration 000050), the role's only write.
pub(crate) const ADMIT_SQL: &str =
    "SELECT public.pd_derived_admit($1,$2,$3::text::uuid,$4,$5::text::jsonb,$6)::text";

/// Who may ask, on the routes' own connection: owner and permission row.
fn authority(
    c: &mut postgres::Client,
    zid: i32,
    uid: i32,
    admin: bool,
) -> anyhow::Result<Result<(), Refusal>> {
    if admin {
        return Ok(Ok(()));
    }
    let owner = c
        .query_opt(OWNER_SQL, &[&zid])?
        .map(|row| row.try_get::<_, Option<i32>>(0))
        .transpose()?
        .flatten();
    if owner != Some(uid) {
        return Ok(decide(false, false, false));
    }
    let permitted: bool = c.query_one(PERMITTED_SQL, &[&uid])?.try_get(0)?;
    Ok(decide(false, true, permitted))
}

// --- the stored pack -------------------------------------------------------------

/// One stored section of a prompt pack, as the pack step stores it: the
/// `pack` attribute (a JSON string) of a `Delphi_NarrativePromptPack` row,
/// keyed (`conversation_id`, `section`), beside the attributes `report_id`,
/// `export_id` and `pack_job_id` that the statements above select on. Every
/// section of a pack carries the same header; the inputs answer is the header
/// and the sections.
// Every field is decoded, so a stored row that is not this shape is refused;
// the version, convention and schema are constants and are not read again.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredSection {
    pub(crate) schema_version: SchemaVersion,
    pub(crate) conversation_id: PublicId,
    pub(crate) report_id: PublicId,
    pub(crate) export_id: ExportId,
    pub(crate) input_digest: Sha256Hex,
    pub(crate) pack_job_id: JobId,
    /// The pack's specification (its key is checked as it is read).
    pub(crate) pack: PromptPackSpec,
    pub(crate) vote_convention: ExportVoteConvention,
    pub(crate) result_schema: ResultSchema,
    pub(crate) section: InputSection,
}

impl StoredSection {
    /// Whether two stored sections are of one pack: the same header.
    fn same_pack(&self, other: &Self) -> bool {
        self.conversation_id == other.conversation_id
            && self.report_id == other.report_id
            && self.export_id == other.export_id
            && self.input_digest == other.input_digest
            && self.pack_job_id == other.pack_job_id
            && self.pack == other.pack
    }
}

/// What the pack read carried across the connection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PackRead {
    /// The report has no stored pack, or its job is not sealed.
    NotReady,
    /// A pack, but not the section asked for.
    NoSection,
    /// More sections or stored bytes than one read carries.
    TooLarge {
        sections: i64,
    },
    Sections {
        job: String,
        stored: Vec<String>,
    },
}

fn read_pack(
    c: &mut postgres::Client,
    env: &str,
    zid: i32,
    report: &str,
    section: Option<&str>,
) -> anyhow::Result<PackRead> {
    let row = c.query_one(
        PACK_SQL,
        &[&env, &zid, &report, &section, &MAX_STORED_BYTES],
    )?;
    let Some(job) = row.try_get::<_, Option<String>>(0)? else {
        return Ok(PackRead::NotReady);
    };
    let sections: i64 = row.try_get(1)?;
    if sections == 0 {
        return Ok(PackRead::NoSection);
    }
    let Some(stored) = row.try_get::<_, Option<Vec<Option<String>>>>(3)? else {
        return Ok(PackRead::TooLarge { sections });
    };
    let sealed = c
        .query_opt(SEALED_SQL, &[&job, &zid, &env])?
        .map(|row| row.try_get::<_, Option<bool>>(0))
        .transpose()?
        .flatten()
        .unwrap_or(false);
    if !sealed {
        return Ok(PackRead::NotReady);
    }
    let stored = stored
        .into_iter()
        .collect::<Option<Vec<String>>>()
        .ok_or_else(|| anyhow::anyhow!("a stored pack section has no pack attribute"))?;
    Ok(PackRead::Sections { job, stored })
}

/// The inputs answer from a pack read, off the connection: every section
/// decoded and of one pack, that pack the one asked for, within the served
/// bounds. A stored pack that does not read as one is unavailable (503), not
/// the client's fault.
pub(crate) fn inputs_answer(
    read: PackRead,
    cid: &PublicId,
    rid: &PublicId,
    section: Option<&SectionName>,
) -> Result<String, Refusal> {
    let stored = match read {
        PackRead::NotReady => return Err(not_ready()),
        PackRead::NoSection => {
            return Err(Refusal::new(
                RefusalCode::SectionNotFound,
                "The report's prompt pack has no such section.",
            ));
        }
        PackRead::TooLarge { sections } => {
            // Sized before it was read: one section is too large to send, or
            // the report must be exported one section at a time.
            return Err(if section.is_some() || sections == 1 {
                Refusal::new(
                    RefusalCode::SectionTooLarge,
                    "A section exceeds 6 MiB; it cannot be exported.",
                )
            } else {
                Refusal::new(
                    RefusalCode::InputsTooLarge,
                    "The report's inputs exceed 99 sections or 6 MiB; export one --section at a time.",
                )
            });
        }
        PackRead::Sections { job, stored } => (job, stored),
    };
    let (job, stored) = stored;
    let corrupt = || unavailable(true);
    let mut sections: Vec<StoredSection> = Vec::with_capacity(stored.len());
    for text in &stored {
        let s: StoredSection = serde_json::from_str(text).map_err(|_| corrupt())?;
        if s.pack_job_id.as_str() != job
            || sections.first().is_some_and(|first| !first.same_pack(&s))
        {
            return Err(corrupt());
        }
        sections.push(s);
    }
    let Some(first) = sections.first() else {
        return Err(not_ready());
    };
    if &first.conversation_id != cid
        || &first.report_id != rid
        || &first.pack.source.conversation_id != cid
        || &first.pack.source.report_id != rid
    {
        return Err(corrupt());
    }
    let bytes = sections
        .iter()
        .map(|s| crate::wire::to_json(&s.section).map(|j| j.len()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| corrupt())?;
    contract::check_inputs_size(&bytes, section.is_some())?;
    let mut sections = sections.into_iter();
    let Some(StoredSection {
        conversation_id,
        report_id,
        export_id,
        input_digest,
        pack_job_id,
        pack,
        section: first_section,
        ..
    }) = sections.next()
    else {
        return Err(not_ready());
    };
    let all: Vec<InputSection> = std::iter::once(first_section)
        .chain(sections.map(|s| s.section))
        .collect();
    let answer = NarrativeInputs {
        schema_version: SchemaVersion,
        conversation_id,
        report_id,
        export_id,
        input_digest,
        pack_job_id,
        topic_namer: pack.topic_namer,
        vote_convention: ExportVoteConvention,
        result_schema: ResultSchema,
        sections: contract::Bounded::new(all).map_err(|_| corrupt())?,
    };
    crate::wire::to_json(&answer).map_err(|_| corrupt())
}

/// The import's inputs against the stored pack: the export it names must be
/// the pack's, with the pack's digest, the pack the import's conversation and
/// report's. Compared before anything is admitted.
pub(crate) fn check_digest(
    import: &NarrativeImport,
    stored: &StoredSection,
) -> Result<(), Refusal> {
    if import.export_id != stored.export_id
        || import.input_digest != stored.input_digest
        || import.conversation_id != stored.conversation_id
        || import.report_id != stored.report_id
    {
        return Err(stale());
    }
    Ok(())
}

/// `pd_derived_admit`'s answer, as the route answers it.
pub(crate) fn admission(reply: &serde_json::Value) -> Result<Admission, Refusal> {
    let replied = || -> Option<ImportReply> {
        Some(ImportReply {
            job_id: JobId::new(reply["job_id"].as_str()?).ok()?,
            state: serde_json::from_value::<JobState>(reply["state"].clone()).ok()?,
        })
    };
    match reply["outcome"].as_str() {
        Some("enqueued") => replied()
            .map(Admission::Enqueued)
            .ok_or_else(|| unavailable(false)),
        Some("existing") => replied()
            .map(Admission::Existing)
            .ok_or_else(|| unavailable(false)),
        Some("conflict") => Err(Refusal::new(
            RefusalCode::ImportConflict,
            "This export already has a different imported result under the same key. Nothing was imported.",
        )),
        Some("refused") => Err(reply["reason"]
            .as_str()
            .and_then(Refusal::from_admission_word)
            .unwrap_or_else(|| unavailable(false))),
        _ => Err(unavailable(false)),
    }
}

// --- the request -----------------------------------------------------------------

/// The inputs query: each key once, the CLI's three keys only.
#[derive(Debug)]
pub(crate) struct InputsQuery {
    pub(crate) conversation_id: PublicId,
    pub(crate) report_id: PublicId,
    pub(crate) section: Option<SectionName>,
}

pub(crate) fn inputs_query(req: &Request) -> Result<InputsQuery, Refusal> {
    let raw = req.query().unwrap_or_default();
    let (mut cid, mut rid, mut section) = (None, None, None);
    let mut seen = std::collections::BTreeSet::new();
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if !seen.insert(k.clone().into_owned()) {
            return Err(report_not_found());
        }
        match k.as_ref() {
            "conversation_id" => cid = Some(v.into_owned()),
            "report_id" => rid = Some(v.into_owned()),
            "section" => section = Some(v.into_owned()),
            _ => return Err(report_not_found()),
        }
    }
    let id = |v: Option<String>| v.and_then(|v| PublicId::new(v).ok());
    let (Some(conversation_id), Some(report_id)) = (id(cid), id(rid)) else {
        return Err(report_not_found());
    };
    let section = match section {
        None => None,
        Some(s) => Some(SectionName::new(s).map_err(|_| {
            Refusal::new(
                RefusalCode::SectionNotFound,
                "The report's prompt pack has no such section.",
            )
        })?),
    };
    Ok(InputsQuery {
        conversation_id,
        report_id,
        section,
    })
}

/// The results request's framing, before its body is read: JSON, and a
/// declared length within 1 MiB. Above it the body is never read (the HTTP
/// layer leaves it unread and closes) and the answer is 413.
pub(crate) fn results_framing(req: &Request) -> Result<(), Refusal> {
    let declared = req
        .headers
        .get("content-length")
        .and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|n| n > contract::MAX_IMPORT_BYTES as u64)
        || req.body.len() > contract::MAX_IMPORT_BYTES
    {
        return Err(Refusal::new(
            RefusalCode::BodyTooLarge,
            "Narrative JSON exceeds 1 MiB.",
        ));
    }
    let json = req.headers.get("content-type").is_some_and(|t| {
        let t = t.trim().to_ascii_lowercase();
        t == "application/json" || t.starts_with("application/json;")
    });
    if !json {
        return Err(Refusal::new(
            RefusalCode::InvalidNarrative,
            "Send the narrative as application/json.",
        ));
    }
    Ok(())
}

/// Requests on these paths the routes do not serve: switched off, or a
/// method the CLI never sends. Handed back to Node.
fn served(app: &App, req: &Request) -> bool {
    app.delphi_narrative.is_some()
        && match req.path() {
            p if p == INPUTS_PATH => req.method == "GET",
            p if p == RESULTS_PATH => req.method == "POST",
            _ => false,
        }
}

/// What a served request answers with.
enum Answer {
    /// The inputs answer, prepared off the runtime's threads.
    Inputs(Prepared),
    /// A small JSON answer (an import's job and state) and its status.
    Json(u16, String),
}

/// An inputs answer ready to send: its bytes (gzip when the client takes it),
/// and the ETag of its uncompressed JSON, as Express would have made it.
pub(crate) struct Prepared {
    pub(crate) body: Vec<u8>,
    pub(crate) gzip: bool,
    pub(crate) etag: String,
}

/// Below this many bytes an answer is sent as it is, as the compression
/// middleware does.
const COMPRESS_FROM: usize = 1024;

/// The inputs answer's JSON as it is sent: compressed when the client takes
/// gzip and it is large enough, with the ETag of the JSON itself. Run in a
/// blocking task, never on a request thread.
pub(crate) fn prepare(json: String, gzip: bool) -> Prepared {
    let etag = route::weak_etag(json.as_bytes());
    if gzip
        && json.len() >= COMPRESS_FROM
        && let Ok(body) = crate::compress::gzip(json.as_bytes())
    {
        return Prepared {
            body,
            gzip: true,
            etag,
        };
    }
    Prepared {
        body: json.into_bytes(),
        gzip: false,
        etag,
    }
}

pub(crate) async fn handle(app: &App, req: &Request, mut res: Res) -> Outgoing {
    if !served(app, req) {
        return route::bad_gateway();
    }
    let Some(n) = &app.delphi_narrative else {
        return route::bad_gateway();
    };
    let inputs = req.path() == INPUTS_PATH;
    // The route sheds itself before it reads anything.
    let Some(place) = n.state.admit() else {
        return refuse(req, res, unavailable(inputs));
    };
    let gzip = route::negotiate_gzip(req);
    let answer = tokio::time::timeout(DEADLINE, async {
        if inputs {
            serve_inputs(app, n, req, &place, gzip)
                .await
                .map(Answer::Inputs)
        } else {
            serve_results(app, n, req, &place)
                .await
                .map(|(status, body)| Answer::Json(status, body))
        }
    })
    .await;
    match answer {
        Ok(Ok(Answer::Inputs(prepared))) => {
            res.set("Cache-Control", "private, no-store");
            // The place goes with the bytes: let go once they are written or
            // the connection drops.
            crate::http::hold_until_written(place);
            route::stored_json(
                req,
                res,
                Some(prepared.body),
                prepared.gzip,
                &prepared.etag,
                true,
            )
        }
        Ok(Ok(Answer::Json(status, body))) => {
            res.set("Cache-Control", "private, no-store");
            route::json_text(req, res, status, body)
        }
        Ok(Err(refusal)) => refuse(req, res, refusal),
        Err(_) => {
            n.state.0.busy.fetch_add(1, Ordering::Relaxed);
            refuse(req, res, unavailable(inputs))
        }
    }
}

fn refuse(req: &Request, mut res: Res, refusal: Refusal) -> Outgoing {
    res.set("Cache-Control", "no-store");
    if refusal.status() == 503 {
        res.set("Retry-After", RETRY_AFTER);
    }
    match crate::wire::to_json(&refusal) {
        Ok(body) => route::json_text(req, res, refusal.status(), body),
        Err(_) => route::bad_gateway(),
    }
}

/// The signed-in account: an OIDC account token, resolved on the routes'
/// identity pool. No token, or one that is not an account's, is 401; the
/// identity database not answering is 503.
async fn signed_in(app: &App, n: &Narrative, req: &Request, inputs: bool) -> Result<i32, Refusal> {
    let Some(raw) = req.headers.get("authorization") else {
        return Err(auth_required());
    };
    match crate::hybrid_read::resolve_or_unavailable(
        Some(raw),
        None,
        app.read_oidc.as_deref(),
        &n.auth,
    )
    .await
    {
        Err(()) => Err(unavailable(inputs)),
        Ok(identity) => identity
            .and_then(|identity| identity.uid())
            .map(|uid| uid.0)
            .ok_or_else(auth_required),
    }
}

/// The conversation's zid, when the report is the conversation's: on the
/// identity pool, two indexed reads of Node's tables.
async fn locate(
    n: &Narrative,
    place: &Place,
    cid: &PublicId,
    rid: &PublicId,
    inputs: bool,
) -> Result<i32, Refusal> {
    let (cid, rid) = (cid.as_str().to_owned(), rid.as_str().to_owned());
    let held = place.clone();
    n.auth
        .with(move |c| {
            let _place = held;
            let Some(zid) = db::zid_for_conversation_id(c, &cid)? else {
                return Ok(None);
            };
            let found = c.query_opt(
                "SELECT 1 FROM reports WHERE report_id=$1 AND zid=$2",
                &[&rid, &zid],
            )?;
            Ok(found.map(|_| zid))
        })
        .await
        .map_err(|_| unavailable(inputs))?
        .ok_or_else(report_not_found)
}

async fn serve_inputs(
    app: &App,
    n: &Narrative,
    req: &Request,
    place: &Place,
    gzip: bool,
) -> Result<Prepared, Refusal> {
    let q = inputs_query(req)?;
    let uid = signed_in(app, n, req, true).await?;
    let zid = locate(n, place, &q.conversation_id, &q.report_id, true).await?;
    let admin = app.legacy_admin_uids.contains(&uid);
    let (env, rid) = (n.env.clone(), q.report_id.as_str().to_owned());
    let section = q.section.as_ref().map(|s| s.as_str().to_owned());
    let held = place.clone();
    let read = n
        .pool
        .with(move |c| {
            let _place = held;
            if let Err(refusal) = authority(c, zid, uid, admin)? {
                return Ok(Err(refusal));
            }
            Ok(Ok(read_pack(c, &env, zid, &rid, section.as_deref())?))
        })
        .await
        .map_err(|_| unavailable(true))??;
    // Decoding, building, serializing, compressing and the ETag run off the
    // connection and off the runtime's threads.
    let held = place.clone();
    tokio::task::spawn_blocking(move || {
        let _place = held;
        inputs_answer(read, &q.conversation_id, &q.report_id, q.section.as_ref())
            .map(|json| prepare(json, gzip))
    })
    .await
    .map_err(|_| unavailable(true))?
}

async fn serve_results(
    app: &App,
    n: &Narrative,
    req: &Request,
    place: &Place,
) -> Result<(u16, String), Refusal> {
    results_framing(req)?;
    // Who is asking, from the headers alone, before the body is decoded.
    let uid = signed_in(app, n, req, false).await?;
    let body = req.body.clone();
    let held = place.clone();
    let import = tokio::task::spawn_blocking(move || {
        let _place = held;
        NarrativeImport::decode(&body)
    })
    .await
    .map_err(|_| unavailable(false))??;
    let zid = locate(n, place, &import.conversation_id, &import.report_id, false).await?;
    let admin = app.legacy_admin_uids.contains(&uid);
    // The pack the import names, on the routes' own connection, after who
    // may ask; then the connection goes back before anything is decoded.
    let (env, rid, export) = (
        n.env.clone(),
        import.report_id.as_str().to_owned(),
        import.export_id.as_str().to_owned(),
    );
    let held = place.clone();
    let found = n
        .pool
        .with(move |c| {
            let _place = held;
            if let Err(refusal) = authority(c, zid, uid, admin)? {
                return Ok(Err(refusal));
            }
            let Some(row) = c.query_opt(EXPORT_SQL, &[&env, &zid, &rid, &export])? else {
                return Ok(Ok(None));
            };
            let (job, pack): (Option<String>, Option<String>) = (row.try_get(0)?, row.try_get(1)?);
            let (Some(job), Some(pack)) = (job, pack) else {
                return Ok(Ok(None));
            };
            let sealed = c
                .query_opt(SEALED_SQL, &[&job, &zid, &env])?
                .map(|row| row.try_get::<_, Option<bool>>(0))
                .transpose()?
                .flatten()
                .unwrap_or(false);
            Ok(Ok(sealed.then_some(pack)))
        })
        .await
        .map_err(|_| unavailable(false))??;
    let Some(pack) = found else {
        return Err(stale());
    };
    let env = contract::Env::new(n.env.as_str()).map_err(|_| unavailable(false))?;
    let held = place.clone();
    let (spec, import_key) = tokio::task::spawn_blocking(move || {
        let _place = held;
        let stored: StoredSection = serde_json::from_str(&pack).map_err(|_| unavailable(false))?;
        check_digest(&import, &stored)?;
        let spec = NarrativeImportSpec::new(
            env,
            stored.pack_job_id.clone(),
            &stored.pack,
            &import,
            None,
            None,
        )?;
        let value = serde_json::to_string(&spec).map_err(|_| unavailable(false))?;
        Ok::<_, Refusal>((value, (spec.key(), stored.pack_job_id)))
    })
    .await
    .map_err(|_| unavailable(false))??;
    // Nowhere to keep the import yet: refused here, before anything is
    // admitted (see `keep_import`).
    keep_import()?;
    let (key, pack_job) = import_key;
    // The private receipt the contract keeps apart from the specification:
    // what the receipt row will hold. It is never written into the
    // specification or the answer.
    let _receipt = ImportingAccount::new(i64::from(uid))
        .map(|account| NarrativeImportReceipt::from_parts(key.clone(), account));
    let (env, code) = (n.env.clone(), n.code.clone());
    let held = place.clone();
    let reply = n
        .pool
        .with(move |c| {
            let _place = held;
            let mut tx = c.transaction()?;
            let text: String = tx
                .query_one(
                    ADMIT_SQL,
                    &[&env, &key.as_str(), &pack_job.as_str(), &zid, &spec, &code],
                )?
                .try_get(0)?;
            // HERE, once migration 000053 is merged (`keep_import`): insert
            // the receipt row and the document on `tx`, so they commit with
            // the admission or not at all.
            tx.commit()?;
            Ok(serde_json::from_str::<serde_json::Value>(&text)?)
        })
        .await
        .map_err(|_| unavailable(false))?;
    let admitted = admission(&reply)?;
    let body = crate::wire::to_json(admitted.reply()).map_err(|_| unavailable(false))?;
    Ok((admitted.status(), body))
}

#[cfg(test)]
#[path = "delphi_narrative_routes_tests.rs"]
mod tests;
