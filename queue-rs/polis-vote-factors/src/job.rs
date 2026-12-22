//! A sibling of PCA, with no dependency on group labels or live routing.
//! Admission and execution independently bind the ordered vote prefix. Only
//! digests, aggregate counts and the excluded comment IDs cross the queue.
//! The source math document and its participant lists stay out of storage here.
use crate::{calibration, encode_calibrated, fit};
use anyhow::{Context, Result, ensure};
use polis_learning_draw::{Expected, Variant};
use polis_pca_kmeans::{Vote, votes::StorageConvention};
use polis_queue_adapter::{
    jobs::math::{
        MathKind, Read, Step, StepFailure, Steps,
        due::MathSettings,
        store::{self, AdmitRequest, ChainKey, JobContext, Output, ResultRow},
    },
    math::{
        capture::{self, Capture, CaptureError, CaptureLimits},
        sha256_hex,
        votes::{self, ReadLimits, VotesError, VotesIdentity, VotesRead},
    },
};
use postgres::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::OnceLock;
use uuid::Uuid;

pub const KIND: MathKind = MathKind::VoteFactors;
const SCHEMA: &str = "polis-math.vote-factors/1";

fn code() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let files: &[&[u8]] = &[
            include_bytes!("fit.rs"),
            include_bytes!("calibration.rs"),
            include_bytes!("job.rs"),
            include_bytes!("snapshot.rs"),
            include_bytes!("lib.rs"),
            include_bytes!("../Cargo.toml"),
            include_bytes!("../../polis-contracts/src/votes.rs"),
            include_bytes!("../../src/math/capture.rs"),
            include_bytes!("../../src/math/canonical.rs"),
            include_bytes!("../../src/math/votes.rs"),
            include_bytes!("../../rust-toolchain.toml"),
            include_bytes!("../../polis-learning-draw/src/model.rs"),
            include_bytes!("../../polis-learning-draw/src/lib.rs"),
            include_bytes!("../../Cargo.lock"),
        ];
        sha256_hex(
            files
                .iter()
                .map(|f| sha256_hex(f))
                .collect::<String>()
                .as_bytes(),
        )
    })
}

fn bytes(s: &str) -> Result<[u8; 32]> {
    ensure!(
        s.len() == 64
            && s.as_bytes()
                .iter()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "factor_digest"
    );
    let mut out = [0; 32];
    for (b, chunk) in out.iter_mut().zip(s.as_bytes().as_chunks::<2>().0) {
        *b = u8::from_str_radix(std::str::from_utf8(chunk)?, 16)?;
    }
    ensure!(out != [0; 32], "factor_identity");
    Ok(out)
}

fn key(env: &str, label: &str, zid: i32) -> ChainKey {
    ChainKey::of(&polis_queue_adapter::math::canonical::canonical_json(
        &json!([SCHEMA, env, label, zid, code()]),
    ))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    schema: String,
    pub(crate) label: String,
    tick: i64,
    cutoff: i64,
    pub(crate) capture: String,
    pub(crate) excluded: Vec<i32>,
    code: String,
    pub(crate) storage_agree: i32,
    pub(crate) rows: u64,
    pub(crate) duplicates: u64,
    pub(crate) votes: String,
}

impl Manifest {
    fn new(c: &Capture, v: &VotesIdentity) -> Self {
        Self {
            schema: SCHEMA.into(),
            label: c.math_env().into(),
            tick: c.math_tick(),
            cutoff: c.t(),
            capture: c.digest(),
            excluded: c
                .moderated_out()
                .union(c.meta_tids())
                .map(|tid| tid.0)
                .collect(),
            code: code().to_owned(),
            storage_agree: v.storage_agree,
            rows: v.rows,
            duplicates: v.exact_duplicates,
            votes: v.sha256.clone(),
        }
    }
    pub(crate) fn check(job: &JobContext) -> Result<Self> {
        let m: Self = serde_json::from_slice(job.manifest())?;
        ensure!(
            job.kind() == KIND
                && job.zid() > 0
                && m.schema == SCHEMA
                && !m.label.trim().is_empty()
                && m.code == code()
                && m.tick == job.order_key()
                && m.tick >= 0
                && m.cutoff > 0
                && m.storage_agree == StorageConvention::CURRENT.agree
                && (1..=fit::MAX_VOTES as u64).contains(&m.rows)
                && m.duplicates < m.rows
                && m.excluded.windows(2).all(|p| p[0] < p[1])
                && job.source_id() == format!("tick:{};capture:{}", m.tick, m.capture)
                && *job.chain_key() == key(job.env(), &m.label, job.zid())
                && serde_json::to_vec(&m)? == job.manifest(),
            "factor_manifest"
        );
        bytes(&m.votes)?;
        bytes(&m.capture)?;
        Ok(m)
    }
    fn binding(&self, j: &JobContext) -> Result<Expected> {
        Ok(Expected {
            zid: j.zid(),
            tick: self.tick,
            last_vote_ms: self.cutoff,
            variant: Variant::Votes,
            chain: bytes(j.chain_key().as_str())?,
            // Cover the entire admitted input, including the vote identity.
            capture: bytes(&sha256_hex(j.manifest()))?,
            code: bytes(code())?,
            output_sha256: [0; 32],
        })
    }
}

/// Expected identity for a specific verified queue context. A later consumer
/// still needs an independent active-generation check and a current clock.
pub fn expected(result: &ResultRow, job: &JobContext) -> Result<Expected> {
    let m = Manifest::check(job)?;
    ensure!(
        result.job_id == job.job_id()
            && result.zid == job.zid()
            && result.root_job_id == job.root_job_id()
            && result.chain_key == *job.chain_key()
            && result.order_key == job.order_key()
            && result.code_digest == code()
            && result.input_digest.as_deref() == Some(sha256_hex(job.manifest()).as_str())
            && sha256_hex(&result.output) == result.output_sha256,
        "factor_result"
    );
    Ok(Expected {
        output_sha256: bytes(&result.output_sha256)?,
        ..m.binding(job)?
    })
}

fn read_votes(db: &mut Client, zid: i32, t: i64) -> Result<VotesRead, VotesError> {
    votes::read_votes_bounded(db, zid, t, &ReadLimits::default(), fit::MAX_VOTES)
}

#[derive(PartialEq)]
enum Due {
    Start(Option<Uuid>),
    Wait(Option<Uuid>),
    Stop(Uuid),
}

// The active-only index cannot find a stopped chain. ended_sql can scan
// every chain in the environment for one conversation, including on the
// recheck under the admission lock. We need the newest ended chain too so
// a permanent refusal does not get fresh attempts on every poll.
fn due(
    client: &mut impl postgres::GenericClient,
    env: &str,
    c: &Capture,
    key: &ChainKey,
) -> Result<Due> {
    let sql = polis_queue_adapter::jobs::math::due::ended_sql();
    let Some(row) = client.query_opt(
        &sql,
        &[&env, &vec![c.zid()], &vec![key.as_str()], &KIND.name()],
    )?
    else {
        return Ok(Due::Start(None));
    };
    let active = row.try_get::<_, String>("state")? == "active";
    let source: String = row.try_get("tail_source_id")?;
    let tick = source
        .strip_prefix("tick:")
        .and_then(|s| s.split_once(';'))
        .context("factor_source")?
        .0
        .parse::<i64>()?;
    ensure!(tick <= c.math_tick(), "factor_tick_rollback");
    if !active {
        return Ok(if tick == c.math_tick() {
            Due::Wait(None)
        } else {
            Due::Start(None)
        });
    }
    let tail: Uuid = row.try_get("tail_job_id")?;
    let status: Option<String> = row.try_get("tail_state")?;
    let has_result = row
        .try_get::<_, Option<String>>("tail_output_sha256")?
        .is_some();
    if !has_result
        && matches!(
            status.as_deref(),
            None | Some("dead" | "cancelled" | "succeeded")
        )
    {
        return Ok(Due::Stop(row.try_get("root_job_id")?));
    }
    if tick == c.math_tick() {
        ensure!(source == c.source_id(), "factor_ambiguous_capture");
        return Ok(Due::Wait(Some(tail)));
    }
    Ok(if has_result {
        Due::Start(Some(tail))
    } else {
        Due::Wait(None)
    })
}

/// One outstanding job per conversation. A quiet tick reuses the same job.
/// No vote read under an admission lock. A changing prefix fails closed in
/// Step::read. Never reconstruct a participant history from PCA's zeros.
pub fn admit(db: &mut Client, s: &MathSettings, zid: i32) -> Result<Option<Uuid>> {
    if !s.conversations.contains(&zid) {
        return Ok(None);
    }
    ensure!(
        zid > 0 && !s.math_env.trim().is_empty() && !s.env.trim().is_empty(),
        "factor_scope"
    );
    let k = key(&s.env, &s.math_env, zid);
    let limits = CaptureLimits {
        projection_bytes: s.max_capture_bytes,
        ..CaptureLimits::default()
    };
    let c = match capture::read_capture(db, zid, &s.math_env, &limits) {
        Ok(c) => c,
        Err(CaptureError::Absent | CaptureError::Uncommitted { .. }) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(c.t() > 0, "factor_cutoff");
    let source = c.source_id();
    let previous = match due(db, &s.env, &c, &k)? {
        Due::Start(prev) => prev,
        Due::Wait(job) => return Ok(job),
        Due::Stop(root) => {
            let mut tx = db.transaction()?;
            tx.batch_execute("SET LOCAL lock_timeout='200ms'; SET LOCAL statement_timeout='2s'")?;
            if store::try_lock_conversation(&mut tx, &s.env, zid)?
                && due(&mut tx, &s.env, &c, &k)? == Due::Stop(root)
            {
                store::end_chain(
                    &mut tx,
                    &s.env,
                    root,
                    store::ChainEnd::Stopped,
                    "factor_tail_terminal",
                )?;
                tx.commit()?;
            }
            return Ok(None);
        }
    };
    let votes = read_votes(db, zid, c.t())?;
    if votes.votes.is_empty() || !votes.votes.iter().any(|v| allowed(&c, v)) {
        return Ok(None);
    }
    let manifest = serde_json::to_vec(&Manifest::new(&c, &votes.identity))?;
    drop(votes);
    let mut tx = db.transaction()?;
    tx.batch_execute("SET LOCAL lock_timeout='200ms'; SET LOCAL statement_timeout='2s'")?;
    if !store::try_lock_conversation(&mut tx, &s.env, zid)? {
        return Ok(None);
    }
    if capture::read_capture_in(&mut tx, zid, &s.math_env, s.max_capture_bytes)?.digest()
        != c.digest()
    {
        return Ok(None);
    }
    match due(&mut tx, &s.env, &c, &k)? {
        Due::Start(prev) if prev == previous => {}
        Due::Wait(job) => return Ok(job),
        _ => return Ok(None),
    }
    let req = AdmitRequest {
        zid,
        kind: KIND,
        chain_key: &k,
        source_id: &source,
        order_key: c.math_tick(),
        code_digest: code(),
        priority: 2,
        max_attempts: 2,
        manifest: &manifest,
        expected_previous: previous,
        inputs: &[],
        refused: None,
    };
    let a = store::admit_in_transaction(&mut tx, &s.env, &req)?.admitted();
    tx.commit()?;
    Ok(a.map(|x| x.job_id))
}

fn allowed(c: &Capture, v: &Vote) -> bool {
    !c.moderated_out().contains(&v.tid) && !c.meta_tids().contains(&v.tid)
}

fn reduce(excluded: &[i32], mut votes: Vec<Vote>) -> Vec<Vote> {
    // The shared reader orders by tid, pid, created, stored choice. Keep
    // the last row in each run, including the shared same-time tie rule.
    votes.retain(|v| excluded.binary_search(&v.tid.0).is_err());
    let mut end = 0;
    for i in 0..votes.len() {
        if i + 1 < votes.len()
            && (votes[i].tid, votes[i].pid) == (votes[i + 1].tid, votes[i + 1].pid)
        {
            continue;
        }
        votes[end] = votes[i];
        end += 1;
    }
    votes.truncate(end);
    votes
}

struct Inputs {
    job: Uuid,
    manifest: String,
    read: VotesRead,
}
struct Factors(MathSettings);
type Failure = StepFailure;

impl Step for Factors {
    fn kind(&self) -> MathKind {
        KIND
    }
    fn read(&self, db: &mut Client, j: &JobContext) -> Result<Read, Failure> {
        let m = Manifest::check(j).map_err(|_| Failure::permanent("factor_manifest"))?;
        if j.env() != self.0.env
            || m.label != self.0.math_env
            || !self.0.conversations.contains(&j.zid())
        {
            return Err(Failure::permanent("factor_scope"));
        }
        let read = read_votes(db, j.zid(), m.cutoff).map_err(|e| match e {
            VotesError::Undecodable { .. } | VotesError::TooManyRows => {
                Failure::permanent("factor_vote_refusal")
            }
            _ => Failure::retry("factor_vote_read"),
        })?;
        let identity = &read.identity;
        if identity.t != m.cutoff
            || identity.storage_agree != m.storage_agree
            || identity.rows != m.rows
            || identity.exact_duplicates != m.duplicates
            || identity.sha256 != m.votes
        {
            return Err(Failure::permanent("factor_votes_changed"));
        }
        Ok(Read::of(Inputs {
            job: j.job_id(),
            manifest: sha256_hex(j.manifest()),
            read,
        }))
    }

    fn run(&self, j: &JobContext, input: Read) -> Result<Output, Failure> {
        let data = input
            .take::<Inputs>()
            .ok_or_else(|| Failure::permanent("factor_inputs"))?;
        if j.job_id() != data.job || data.manifest != sha256_hex(j.manifest()) {
            return Err(Failure::permanent("factor_wrong_job"));
        }
        let m = Manifest::check(j).map_err(|_| Failure::permanent("factor_manifest"))?;
        let id = m
            .binding(j)
            .map_err(|_| Failure::permanent("factor_identity"))?;
        let votes = reduce(&m.excluded, data.read.votes);
        let fitted = fit::fit(&votes).map_err(|_| Failure::permanent("factor_fit"))?;
        let coef = calibration::calibrate(&votes);
        let output = encode_calibrated(&fitted, &id, coef)
            .map_err(|_| Failure::permanent("factor_output"))?;
        let facts = json!({"schema":SCHEMA, "shadow":true, "tick":id.tick, "cutoff":id.last_vote_ms,
            "vote_rows":m.rows, "used":votes.len(), "statements":fitted.rows.len(), "calibrated":coef.map(|v|v.is_some())});
        Ok(Output {
            output,
            input: Some(j.manifest().to_vec()),
            code_digest: code().to_owned(),
            facts,
        })
    }
}

pub fn steps(s: &MathSettings) -> Steps {
    Steps::new().with(Box::new(Factors(s.clone())))
}
