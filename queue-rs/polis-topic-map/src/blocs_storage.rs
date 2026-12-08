//! Immutable, private capture for the bounded blocs analysis. Nothing is
//! admitted by default. Calculation uses only the persisted atom on retries.
use crate::blocs_numbers::{FailureKind, Refusal};
use crate::{from_run, report_numbers as report, stored, worker};
use polis_queue_adapter::jobs::names_of;
use postgres::{Client, IsolationLevel};
use report::contract::Inputs as ReportInputs;
use report::votes::VoteChoice;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// The capture facts stored as the family's `capture` row: the contract file
/// shared with the readers of the family.
#[path = "../../polis-contracts/src/blocs_capture.rs"]
pub mod capture;

pub const SWITCH: &str = "POLIS_JOBS_BLOCS_NUMBERS";
pub const OPERATION: &str = "blocs_numbers";
pub const FAMILY: &str = "Delphi_Blocs";
pub const ATOM_SCHEMA: &str = "polis-blocs.inputs/1";
pub const MAX_ATOM_BYTES: usize = 8 * 1024 * 1024;
/// Admission's refusal of a math environment the capture row cannot hold
/// ([`capture::env_fits`]).
pub const MATH_ENV_REFUSED: &str = "The math environment must have 1 to 999 characters.";
const LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub env: String,
    pub conversation_id: i32,
    pub artifact_id: String,
    pub batch_id: String,
    pub scope: String,
    pub selection: Option<String>,
    pub map_sha256: String,
    pub map: Value,
    pub embedding_receipt: Value,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Embedding {
    pub id: i32,
    pub text_sha256: String,
    pub vector: Vec<f32>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SparseVote {
    pub person: i32,
    pub statement: i32,
    pub choice: VoteChoice,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Inputs {
    #[serde(flatten)]
    pub report: ReportInputs,
    pub source: Source,
    pub embeddings: Vec<Embedding>,
    pub votes: Vec<SparseVote>,
    pub people: Vec<i32>,
    /// Private participant id to captured group index; new voters may be absent.
    pub membership: BTreeMap<i32, usize>,
    pub math_geometry: Value,
    pub rule_version: String,
}

fn validate(inputs: &Inputs) -> Result<(), String> {
    if inputs.votes.len() > 1_000_000 || inputs.report.conversation.comments.submitted > 10_000 {
        return Err("blocs_capture_bound".into());
    }
    let people: BTreeSet<_> = inputs.people.iter().copied().collect();
    if people.len() != inputs.people.len()
        || people.len() != inputs.report.conversation.participants as usize
    {
        return Err("blocs_people_totals".into());
    }
    let embedded: BTreeSet<_> = inputs.embeddings.iter().map(|e| e.id).collect();
    let observed: BTreeSet<_> = inputs
        .votes
        .iter()
        .filter(|v| embedded.contains(&v.statement))
        .map(|v| v.statement)
        .collect();
    if observed.len() > 1_000 || people.len().saturating_mul(observed.len()) > 2_000_000 {
        return Err("blocs_work_bound".into());
    }
    if inputs.report.math.is_none()
        || inputs.report.freshness.is_none()
        || inputs.rule_version != "1"
    {
        return Err("blocs_capture_metadata".into());
    }
    let comments: BTreeMap<_, _> = inputs.report.comments.iter().map(|c| (c.id, c)).collect();
    let mut pairs = BTreeSet::new();
    if inputs.votes.iter().any(|v| {
        !people.contains(&v.person)
            || !comments.contains_key(&v.statement)
            || !pairs.insert((v.person, v.statement))
    }) || inputs
        .membership
        .values()
        .any(|g| *g >= inputs.report.groups.len())
    {
        return Err("blocs_sparse_shape".into());
    }
    let mut embedded = BTreeSet::new();
    if inputs.embeddings.iter().any(|e| {
        !embedded.insert(e.id)
            || e.vector.is_empty()
            || e.vector.iter().any(|v| !v.is_finite())
            || comments
                .get(&e.id)
                .is_none_or(|c| sha(c.text.as_bytes()) != e.text_sha256)
    }) {
        return Err("blocs_embedding_shape".into());
    }
    if inputs.source.map["run"]["jobId"] != inputs.report.run.job_id
        || inputs.source.selection != inputs.report.run.selection
    {
        return Err("blocs_source_binding".into());
    }
    Ok(())
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
/// The sources that determine the stored numbers, including the contract and
/// vote boundary. This is recorded as the admitted job's code identity.
pub fn code_digest() -> String {
    let mut hasher = Sha256::new();
    for bytes in [
        include_bytes!("blocs_storage.rs").as_slice(),
        include_bytes!("report_numbers.rs").as_slice(),
        include_bytes!("../../src/jobs/reuse.rs").as_slice(),
        include_bytes!("../../src/jobs/names_of.rs").as_slice(),
        include_bytes!("from_run.rs").as_slice(),
        include_bytes!("../../polis-contracts/src/topic_report/mod.rs").as_slice(),
        include_bytes!("blocs_numbers/mod.rs").as_slice(),
        include_bytes!("blocs_numbers/contract.rs").as_slice(),
        include_bytes!("blocs_numbers/analysis.rs").as_slice(),
        include_bytes!("blocs_numbers/numerics.rs").as_slice(),
        include_bytes!("../../polis-contracts/src/votes.rs").as_slice(),
        include_bytes!("../../polis-contracts/src/blocs_capture.rs").as_slice(),
        include_bytes!("../Cargo.toml").as_slice(),
    ] {
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    format!("{:x}", hasher.finalize())
}

fn bad(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Identity binds the exact captured bytes, including their read time, math
/// generation and source run. A retry of admission uses the same specification;
/// a deliberate new capture is a new job, even for the same topic run.
pub fn specification(env: &str, zid: i32, inputs: &Inputs) -> Result<Value, String> {
    let spec = specification_unchecked(env, zid, inputs)?;
    validate(inputs)?;
    Ok(spec)
}

fn specification_unchecked(env: &str, zid: i32, inputs: &Inputs) -> Result<Value, String> {
    validate(inputs)?;
    if inputs.source.env != env || inputs.source.conversation_id != zid {
        return Err("blocs_source_binding".into());
    }
    let wire = format!(
        "{{\"schema\":\"{ATOM_SCHEMA}\",\"inputs\":{}}}",
        serde_json::to_string(inputs).map_err(bad)?
    );
    if wire.len() > MAX_ATOM_BYTES {
        return Err("blocs_atom_too_large".into());
    }
    let digest = sha(wire.as_bytes());
    let key = sha(serde_json::to_string(&json!({
        "operation": OPERATION, "version": 1, "env": env, "zid": zid,
        "source": inputs.report.run.job_id, "atom_sha256": digest,
    }))
    .map_err(bad)?
    .as_bytes());
    Ok(
        json!({"schema": crate::derived::SPEC_SCHEMA, "operation": OPERATION,
        "version": 1, "env": env, "key": key,
        "source": {"job_id": inputs.report.run.job_id, "conversation_id": zid,
            "artifact_id": inputs.source.artifact_id, "batch_id": inputs.source.batch_id,
            "scope": inputs.source.scope, "selection": inputs.source.selection,
            "map_sha256": inputs.source.map_sha256,
            "embedding_sha256": inputs.source.embedding_receipt["sha256"]},
        "atom": {"schema": ATOM_SCHEMA, "sha256": digest, "wire": wire}}),
    )
}

/// The graph's only writer: the existing derived admission function links the
/// source run and atom in one transaction. Launch limits are cooperative: all
/// callers of this entry point serialize on report-only transaction locks.
/// Direct SQL admission is not covered. No publication or worker is enabled.
/// A math environment the capture row cannot hold is refused before the
/// transaction ([`MATH_ENV_REFUSED`]).
pub fn admit(
    client: &mut Client,
    enabled: bool,
    spec: &Value,
    code: &str,
) -> Result<Value, String> {
    if !enabled {
        return Ok(json!({"outcome": "switched_off"}));
    }
    let env = spec["env"].as_str().ok_or("blocs_env")?;
    let zid = i32::try_from(
        spec["source"]["conversation_id"]
            .as_i64()
            .ok_or("blocs_conversation")?,
    )
    .map_err(bad)?;
    let inputs = atom(spec, env, zid)?;
    // The capture row holds the math environment, so one it cannot hold is
    // refused here, before anything is queued or stored, never by the job
    // after it has computed. The contract's own rule.
    if !inputs
        .report
        .math
        .as_ref()
        .is_some_and(|math| capture::env_fits(&math.env))
    {
        return Ok(json!({"outcome": "refused", "reason": MATH_ENV_REFUSED}));
    }
    let key = spec["key"].as_str().ok_or("blocs_key")?;
    let mut stored_spec = spec.clone();
    let atom_wire = stored_spec["atom"]
        .as_object_mut()
        .ok_or("blocs_atom_missing")?
        .remove("wire")
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or("blocs_atom_missing")?;
    let wire = stored_spec.to_string();
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .map_err(bad)?;
    tx.batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='200ms'; SET LOCAL idle_in_transaction_session_timeout='30s'").map_err(bad)?;
    // Exact retries precede every quota, including a busy admission lock.
    // The SQL function still checks the complete identity before reusing it.
    let exists = |tx: &mut postgres::Transaction<'_>| -> Result<bool, String> {
        tx.query_one(
            "SELECT EXISTS(SELECT FROM public.delphi_result_jobs WHERE job_config#>>'{derived,key}'=$1)",
            &[&key],
        ).map_err(bad)?.try_get(0).map_err(bad)
    };
    if !exists(&mut tx)? {
        // One launch set per database, across environments. A conversation
        // cannot evade its limits by changing the requested environment.
        for lock in [
            "SELECT pg_try_advisory_xact_lock(hashtextextended('[\"pd:topic-report:launch\"]',0))",
            "SELECT pg_try_advisory_xact_lock(hashtextextended(jsonb_build_array('pd:topic-report:conversation',$1::integer)::text,0))",
        ] {
            let args: &[&(dyn postgres::types::ToSql + Sync)] =
                if lock.contains("$1") { &[&zid] } else { &[] };
            if !tx
                .query_one(lock, args)
                .map_err(bad)?
                .try_get::<_, bool>(0)
                .map_err(bad)?
            {
                return Ok(
                    json!({"outcome":"refused", "reason":"Report admission is busy; retry the same request."}),
                );
            }
        }
        // READ COMMITTED takes a fresh snapshot after lock acquisition. An
        // identical request may have committed since the first lookup.
        if !exists(&mut tx)? {
            let reason: Option<String> = tx.query_one(
                "SELECT CASE
                   WHEN count(*) FILTER (WHERE conversation_id=$1) >= 10
                     THEN 'This conversation already has ten report snapshots.'
                   WHEN count(*) FILTER (WHERE conversation_id=$1 AND status NOT IN ('COMPLETED','FAILED','CANCELLED')) > 0
                     THEN 'A report generation is already active for this conversation.'
                   WHEN count(*) FILTER (WHERE status NOT IN ('COMPLETED','FAILED','CANCELLED')) > 0
                     THEN 'A report generation is already active in the launch set.'
                   WHEN count(*) FILTER (WHERE conversation_id=$1 AND created_at::timestamptz > statement_timestamp()-interval '1 hour') > 0
                     THEN 'This conversation already captured a report within the last hour.'
                 END
                 FROM public.delphi_result_jobs
                 WHERE job_config#>>'{derived,operation}' IN ('topic_report_numbers','blocs_numbers')",
                &[&zid.to_string()],
            ).map_err(bad)?.try_get(0).map_err(bad)?;
            if let Some(reason) = reason {
                return Ok(json!({"outcome":"refused", "reason":reason}));
            }
        }
    }
    let reply = tx
        .query_one(
            "SELECT public.pd_blocs_admit($1,$2,$3::text::uuid,$4,$5::text::jsonb,$6,$7)",
            &[
                &env,
                &key,
                &inputs.report.run.job_id,
                &zid,
                &wire,
                &atom_wire,
                &code,
            ],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    tx.commit().map_err(bad)?;
    Ok(reply)
}

pub fn atom(spec: &Value, env: &str, zid: i32) -> Result<Inputs, String> {
    let wire = spec["atom"]["wire"].as_str().ok_or("blocs_atom_missing")?;
    if wire.len() > MAX_ATOM_BYTES
        || spec["atom"]["schema"] != ATOM_SCHEMA
        || spec["atom"]["sha256"] != sha(wire.as_bytes())
    {
        return Err("blocs_atom_digest".into());
    }
    let envelope: Value = serde_json::from_str(wire).map_err(bad)?;
    if envelope["schema"] != ATOM_SCHEMA || envelope.as_object().is_none_or(|o| o.len() != 2) {
        return Err("blocs_atom_schema".into());
    }
    let inputs: Inputs = serde_json::from_value(envelope["inputs"].clone()).map_err(bad)?;
    if specification_unchecked(env, zid, &inputs)? != *spec {
        return Err("blocs_atom_binding".into());
    }
    Ok(inputs)
}

/// Returns None for existing operations. Only this job's recorded atom is read;
/// no vote, math or comment query is possible during execution or a retry.
pub fn read_job(
    client: &mut Client,
    env: &str,
    job: &str,
) -> Result<Option<(i32, Inputs)>, String> {
    client.set_deadline(Some(Instant::now() + LIMIT));
    client.set_io_timeout(Some(Duration::from_secs(2)));
    client
        .batch_execute("SET statement_timeout='2s'; SET lock_timeout='200ms'")
        .map_err(bad)?;
    let record: Option<Value> = client
        .query_one(
            "SELECT public.pd_run_record($1,$2::text::uuid)",
            &[&env, &job],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    let record = record.ok_or("blocs_job_missing")?;
    let spec = &record["config_effective"]["derived"];
    if spec["operation"] != OPERATION {
        return Ok(None);
    }
    let zid = i32::try_from(record["zid"].as_i64().ok_or("blocs_conversation")?).map_err(bad)?;
    if record["job_id"] != job
        || record["config_effective"]["result_scope"]
            != format!("derived:{}", spec["key"].as_str().unwrap_or_default())
    {
        return Err("blocs_job_binding".into());
    }
    let wire: Option<String> = client
        .query_one(
            "SELECT public.pd_blocs_atom($1,$2::text::uuid)",
            &[&env, &job],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    let mut hydrated = spec.clone();
    hydrated["atom"]["wire"] = json!(wire.ok_or("blocs_atom_missing")?);
    Ok(Some((zid, atom(&hydrated, env, zid)?)))
}

/// The source run's creation time as its run record writes it, cut to 48
/// characters as the blocs route cut it. Read once by the worker, on the
/// reader connection `read_job` used, with the call `read_job` already
/// makes; it reads no input, vote, comment or math row. Null when the record
/// has no time or there is no record.
pub fn source_created_at(
    client: &mut Client,
    env: &str,
    source_job: &str,
) -> Result<Option<String>, String> {
    client
        .query_one(
            "SELECT left(public.pd_run_record($1,$2::text::uuid)->>'created_at',48)",
            &[&env, &source_job],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)
}

/// The capture row's value, from the stored input alone: its read time,
/// conversation totals, math result and source run, the input's digest
/// (`sha256`, as the job's configuration names it) and the source run's
/// creation time. The vote time (`newest_vote_created_ms`) is left out: it is
/// one participant's.
pub fn capture_facts(
    inputs: &Inputs,
    sha256: &str,
    source_created_at: Option<&str>,
) -> Result<capture::BlocsCapture, String> {
    let math = inputs.report.math.as_ref().ok_or("blocs_math_missing")?;
    capture::BlocsCapture::new(
        sha256,
        inputs.report.read_at_ms,
        inputs
            .report
            .freshness
            .as_ref()
            .map(|f| capture::CaptureFreshness {
                vote_count: f.vote_count,
                comment_count: f.comment_count,
            }),
        capture::CaptureMath {
            env: math.env.clone(),
            tick: math.tick,
        },
        &inputs.report.run.job_id,
        source_created_at,
    )
    .map_err(|e| e.to_string())
}

fn pinned_embedding_model(models: &Value) -> Result<String, String> {
    let model = models["embed"]
        .as_str()
        .ok_or("blocs_embedding_model_missing")?;
    if !polis_queue_adapter::jobs::reuse::pinned(model) {
        return Err("blocs_embedding_model_unpinned".into());
    }
    Ok(model.to_owned())
}

/// A named run copies its source's positions and assignments into its own batch.
/// Verify both content digests before using the source's artifact and model.
pub fn named_embedding_source(
    map: &from_run::Plan,
    read_record: impl FnOnce(uuid::Uuid) -> Result<Option<Value>, postgres::Error>,
) -> Result<(String, String), String> {
    const INVALID_SOURCE: &str = "blocs_names_of_source";
    let job = uuid::Uuid::parse_str(map.names_of.as_str().ok_or(INVALID_SOURCE)?)
        .map_err(|_| INVALID_SOURCE)?;
    let record = read_record(job)
        .map_err(|_| INVALID_SOURCE)?
        .ok_or(INVALID_SOURCE)?;
    let source = names_of::plan(
        &job.to_string(),
        map.run.conversation_id,
        map.run.selection.as_deref().ok_or(INVALID_SOURCE)?,
        &record,
    )
    .map_err(|_| INVALID_SOURCE)?;
    let [positions, assignments] = source.families.as_slice() else {
        return Err(INVALID_SOURCE.into());
    };
    let [copied_positions, copied_assignments, ..] = map.inputs.as_slice() else {
        return Err(INVALID_SOURCE.into());
    };
    if positions.sha256 != copied_positions.sha256
        || assignments.sha256 != copied_assignments.sha256
    {
        return Err(INVALID_SOURCE.into());
    }
    Ok((
        positions.artifact_id.clone(),
        pinned_embedding_model(&record["manifest"]["models"])?,
    ))
}

/// Source reads use the artifact recorded by the succeeded run, never a served
/// pointer. A closed embedding set is checked in full before visible rows are
/// retained. The snapshot keeps those rows so later pruning cannot break replay.
pub fn source(
    client: &mut Client,
    env: &str,
    job: &str,
    zid: i32,
) -> Result<(Source, Vec<Embedding>), String> {
    let (plan, map) = report::source_map(client, env, job, zid)?;
    if plan.run.selection.as_deref().is_none_or(str::is_empty) {
        return Err("blocs_selection_missing".into());
    }
    let artifact = plan.stored.as_ref().ok_or("blocs_source_map_missing")?;
    let own_model = plan
        .names_of
        .is_null()
        .then(|| pinned_embedding_model(&plan.run.models))
        .transpose()?;

    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(bad)?;
    tx.batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='200ms'; SET LOCAL idle_in_transaction_session_timeout='30s'").map_err(bad)?;
    let read_record = |source_job: uuid::Uuid| {
        tx.query_one(
            "WITH source AS MATERIALIZED (SELECT public.pd_run_record($1,$2) AS record)
             SELECT CASE WHEN octet_length(record::text) <= $3 THEN record END FROM source",
            &[&env, &source_job, &(MAX_ATOM_BYTES as i32)],
        )?
        .try_get(0)
    };
    let (embedding_artifact, model) = match own_model {
        Some(model) => (artifact.artifact_id.clone(), model),
        None => named_embedding_source(&plan, read_record)?,
    };
    let receipt: Option<Value> = tx
        .query_one(
            "SELECT public.pd_embedding_set($1,$2::text::uuid,$3)",
            &[&env, &embedding_artifact, &model],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    let receipt = receipt.ok_or("blocs_embedding_set_missing")?;
    let dims = receipt["dims"].as_u64().ok_or("blocs_embedding_dims")?;
    let count = receipt["row_count"]
        .as_u64()
        .ok_or("blocs_embedding_rows")?;
    if receipt["schema"] != "delphi-embedding-set/1"
        || receipt["zid"] != zid
        || receipt["model"] != model
        || dims == 0
        || dims > 2000
        || count > 10_000
        || count.saturating_mul(dims * 4 + 128) > MAX_ATOM_BYTES as u64
        || model.rsplit(':').next().and_then(|s| s.parse::<u64>().ok()) != Some(dims)
    {
        return Err("blocs_embedding_receipt".into());
    }
    let batch = receipt["batch_id"]
        .as_str()
        .ok_or("blocs_embedding_batch")?;
    // Guard aggregate bytes in SQL before any arrays cross the connection.
    let rows = tx.query("WITH rows AS MATERIALIZED (SELECT * FROM public.pd_embedding_rows($1,$2::text::uuid,$3) LIMIT 10001), bounded AS (SELECT *,sum(pg_column_size(embedding)+64) OVER () AS bytes FROM rows) SELECT tid,encode(text_sha,'hex'),CASE WHEN bytes<=8388608 AND cardinality(embedding)<=2000 THEN embedding END,encode(sha256(array_send(embedding)),'hex') FROM bounded ORDER BY tid", &[&env,&batch,&model]).map_err(bad)?;
    if rows.len() as u64 != count {
        return Err("blocs_embedding_count".into());
    }
    let mut embeddings = Vec::new();
    let mut lines = Vec::new();
    for row in rows {
        let id: i32 = row.try_get(0).map_err(bad)?;
        let text_sha256: String = row.try_get(1).map_err(bad)?;
        let vector: Vec<f32> = row
            .try_get::<_, Option<Vec<f32>>>(2)
            .map_err(bad)?
            .ok_or("blocs_embedding_bytes")?;
        if vector.len() as u64 != dims
            || vector.iter().any(|v| !v.is_finite())
            || text_sha256.len() != 64
        {
            return Err("blocs_embedding_shape".into());
        }
        lines.push(format!(
            "{id}:{text_sha256}:{}",
            row.try_get::<_, String>(3).map_err(bad)?
        ));
        embeddings.push(Embedding {
            id,
            text_sha256,
            vector,
        });
    }
    if receipt["sha256"] != sha(lines.join("\n").as_bytes()) {
        return Err("blocs_embedding_digest".into());
    }
    tx.commit().map_err(bad)?;
    Ok((
        Source {
            env: env.into(),
            conversation_id: zid,
            artifact_id: artifact.artifact_id.clone(),
            batch_id: artifact.batch_id.clone(),
            scope: plan.run.scope,
            selection: plan.run.selection,
            map_sha256: artifact.sha256.clone(),
            map,
            embedding_receipt: receipt,
        },
        embeddings,
    ))
}

/// Only the participation reader connects here. ACCESS SHARE on conversations,
/// comments, votes, math_main and math_bidtopid lasts for the read transaction:
/// 2 s per statement, 30 s connection deadline. No row locks and no writes.
pub fn capture(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    source: Source,
    embeddings: Vec<Embedding>,
) -> Result<Inputs, String> {
    let (run, topics) = report::topics_from_map(
        &source.map,
        source.map["run"]["jobId"]
            .as_str()
            .ok_or("blocs_source_job")?,
        source.selection.clone(),
    )?;
    let captured = report::capture_sparse(client, zid, math_env, run, topics)?;
    assemble(captured, source, embeddings)
}

pub fn assemble(
    captured: report::SparseCapture,
    source: Source,
    embeddings: Vec<Embedding>,
) -> Result<Inputs, String> {
    let visible: BTreeMap<_, _> = captured.inputs.comments.iter().map(|c| (c.id, c)).collect();
    let map_ids: BTreeSet<i32> = source.map["points"]["id"]
        .as_array()
        .ok_or("blocs_source_ids")?
        .iter()
        .map(|v| i32::try_from(v.as_i64().ok_or("blocs_source_id")?).map_err(bad))
        .collect::<Result<_, _>>()?;
    let mut kept = Vec::new();
    for e in embeddings {
        if let Some(c) = visible.get(&e.id).filter(|_| map_ids.contains(&e.id)) {
            if sha(c.text.as_bytes()) != e.text_sha256 {
                return Err("blocs_embedding_text_mismatch".into());
            }
            kept.push(e);
        }
    }
    let ids: BTreeSet<_> = kept.iter().map(|e| e.id).collect();
    if visible
        .keys()
        .filter(|id| map_ids.contains(id))
        .any(|id| !ids.contains(id))
    {
        return Err("blocs_embedding_missing_visible_statement".into());
    }
    let inputs = Inputs {
        report: captured.inputs,
        source,
        embeddings: kept,
        votes: captured
            .votes
            .into_iter()
            .map(|((person, statement), choice)| SparseVote {
                person,
                statement,
                choice,
            })
            .collect(),
        people: captured.voters.into_iter().collect(),
        membership: captured.membership,
        math_geometry: captured.math_geometry,
        rule_version: "1".into(),
    };
    validate(&inputs)?;
    Ok(inputs)
}

/// Adapt private storage to the pure calculator's stable interface. Statements
/// outside the pinned map remain in freshness/participation totals but cannot
/// enter the analysis. No signs are translated by arithmetic here.
pub fn computation_capture(inputs: &Inputs) -> Result<crate::blocs_numbers::Capture, String> {
    use crate::blocs_numbers as compute;
    use report::votes::StorageConvention;
    validate(inputs)?;
    let points = &inputs.source.map["points"];
    let ids = points["id"].as_array().ok_or("blocs_map_ids")?;
    let xs = points["x"].as_array().ok_or("blocs_map_x")?;
    let ys = points["y"].as_array().ok_or("blocs_map_y")?;
    if ids.len() != xs.len() || ids.len() != ys.len() {
        return Err("blocs_map_shape".into());
    }
    let mut positions = BTreeMap::new();
    for ((id, x), y) in ids.iter().zip(xs).zip(ys) {
        let id = i32::try_from(id.as_i64().ok_or("blocs_map_id")?).map_err(bad)?;
        let position = [
            x.as_f64().ok_or("blocs_map_x")?,
            y.as_f64().ok_or("blocs_map_y")?,
        ];
        if position.iter().any(|v| !v.is_finite()) || positions.insert(id, position).is_some() {
            return Err("blocs_map_shape".into());
        }
    }
    let comments: BTreeMap<_, _> = inputs.report.comments.iter().map(|c| (c.id, c)).collect();
    let statements: Vec<_> = inputs
        .embeddings
        .iter()
        .map(|e| {
            let comment = comments.get(&e.id).ok_or("blocs_statement_missing")?;
            Ok(compute::Statement {
                id: i64::from(e.id),
                text: comment.text.clone(),
                position: *positions.get(&e.id).ok_or("blocs_position_missing")?,
                topics: inputs
                    .report
                    .topics
                    .iter()
                    .filter(|t| t.comments.contains(&e.id))
                    .map(|t| compute::TopicMembership {
                        level: t.level as usize,
                        cluster: i64::from(t.cluster),
                    })
                    .collect(),
                embedding: e.vector.iter().map(|v| f64::from(*v)).collect(),
            })
        })
        .collect::<Result<_, String>>()?;
    let statement_ids: BTreeSet<_> = statements.iter().map(|s| s.id).collect();
    let people = inputs
        .people
        .iter()
        .map(|pid| compute::Person {
            id: i64::from(*pid),
            group: inputs
                .membership
                .get(pid)
                .map(|index| i64::from(inputs.report.groups[*index].id)),
        })
        .collect();
    let groups = inputs
        .report
        .groups
        .iter()
        .enumerate()
        .map(|(i, g)| compute::Group {
            id: i64::from(g.id),
            label: if i < 26 {
                ((b'A' + i as u8) as char).to_string()
            } else {
                format!("Group {}", g.id)
            },
        })
        .collect();
    let spec = specification(&inputs.source.env, inputs.source.conversation_id, inputs)?;
    Ok(compute::Capture {
        schema: ATOM_SCHEMA.into(),
        source: compute::Source {
            run: inputs.report.run.job_id.clone(),
            selection: inputs
                .source
                .selection
                .clone()
                .ok_or("blocs_selection_missing")?,
            // This is the verified topic-map codec digest, not the sealed
            // artifact payload hash. The atom also binds its UUID and batch.
            artifact_sha256: inputs.source.map_sha256.clone(),
            embedding_sha256: compute::embedding_digest(&statements),
            capture_ms: inputs.report.read_at_ms,
            math_tick: inputs
                .report
                .math
                .as_ref()
                .ok_or("blocs_math_missing")?
                .tick,
            input_sha256: spec["atom"]["sha256"]
                .as_str()
                .ok_or("blocs_atom_digest")?
                .into(),
        },
        storage_agree: StorageConvention::CURRENT.agree,
        submitted_statements: inputs.report.conversation.comments.submitted as usize,
        conversation_people: inputs.report.conversation.participants as usize,
        groups: Some(groups),
        people,
        statements,
        votes: inputs
            .votes
            .iter()
            .filter(|v| statement_ids.contains(&i64::from(v.statement)))
            .map(|v| compute::SparseVote {
                person: i64::from(v.person),
                statement: i64::from(v.statement),
                storage_value: StorageConvention::CURRENT.encode(v.choice),
            })
            .collect(),
    })
}

/// Compute from the immutable capture only. Refusals propagate without
/// publishing a placeholder or turning missing evidence into measured zero.
/// The family has three rows: the document, its digest and the capture facts
/// (`source_created_at` is the worker's one read, [`source_created_at`]).
pub fn select(
    inputs: &Inputs,
    zid: i32,
    job: &str,
    source_created_at: Option<&str>,
) -> Result<String, Refusal> {
    let capture = computation_capture(inputs).map_err(|_| Refusal {
        kind: FailureKind::InvalidInput,
        reason: "stored capture adaptation".into(),
    })?;
    let document = crate::blocs_numbers::compute(&capture)?;
    let document = serde_json::to_value(document).map_err(|_| Refusal {
        kind: FailureKind::InvalidInput,
        reason: "document serialization".into(),
    })?;
    let facts =
        capture_facts(inputs, &capture.source.input_sha256, source_created_at).map_err(|_| {
            Refusal {
                kind: FailureKind::InvalidInput,
                reason: "capture facts".into(),
            }
        })?;
    encode_result(&document, &facts, zid, job)
}

/// Bounded queue code containing the numerical category and reason. Reasons
/// originate in the calculator/codec, never in captured text or database errors.
pub fn refusal_code(refusal: &Refusal) -> String {
    let kind = match refusal.kind {
        FailureKind::MissingPrerequisite => "missing_prerequisite",
        FailureKind::InvalidInput => "invalid_input",
        FailureKind::SizeRefusal => "size_refusal",
    };
    let reason: String = refusal
        .reason
        .chars()
        .take(160)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("blocs_{kind}_{reason}")
}

/// The family as the job publishes it: the document, its digest and the
/// capture facts, in that order. Publication uses the existing fence, seal and
/// finalization path.
pub fn encode_result(
    document: &Value,
    facts: &capture::BlocsCapture,
    zid: i32,
    job: &str,
) -> Result<String, Refusal> {
    let document = document_text(document)?;
    let facts = facts.encode().map_err(|_| Refusal {
        kind: FailureKind::InvalidInput,
        reason: "capture facts".into(),
    })?;
    let digest = sha(document.as_bytes());
    encode_parts(
        &[
            ("document", &document),
            ("sha256", &digest),
            (capture::PART, &facts),
        ],
        zid,
        job,
    )
}

/// The family as results stored before the capture row have it: the document
/// and its digest only. Readers' tests use it for the older form.
pub fn encode_document(document: &Value, zid: i32, job: &str) -> Result<String, Refusal> {
    let document = document_text(document)?;
    let digest = sha(document.as_bytes());
    encode_parts(&[("document", &document), ("sha256", &digest)], zid, job)
}

fn document_text(document: &Value) -> Result<String, Refusal> {
    serde_json::to_string(document).map_err(|_| Refusal {
        kind: FailureKind::InvalidInput,
        reason: "document serialization".into(),
    })
}

/// The codec row bound includes escaping and metadata, not just the body's
/// raw bytes.
fn encode_parts(parts: &[(&str, &str)], zid: i32, job: &str) -> Result<String, Refusal> {
    let mut wire = format!(
        "{{\"codec\":\"delphi-storage-codec/1\",\"family\":\"{FAMILY}\",\"key\":[\"conversation_id\",\"part\"]}}\n"
    );
    for &(part, body) in parts {
        let s = |v: &str| format!("{{\"S\":{}}}", stored::canonical_string(v));
        let fields = BTreeMap::from([
            ("body", s(body)),
            ("conversation_id", s(&zid.to_string())),
            ("job_id", s(job)),
            ("part", s(part)),
        ]);
        let row = format!(
            "{{{}}}",
            fields
                .into_iter()
                .map(|(k, v)| format!("\"{k}\":{v}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        if row.len() > 1_048_576 {
            return Err(Refusal {
                kind: FailureKind::SizeRefusal,
                reason: "codec row byte limit".into(),
            });
        }
        wire.push_str(&row);
        wire.push('\n');
    }
    Ok(wire)
}

/// Explicit operator admission only. The read login has no queue fallback.
pub fn command(
    get: impl Fn(&str) -> Option<String>,
    env: &str,
    job: &str,
    zid: i32,
    math_env: &str,
) -> Result<Value, String> {
    if get(SWITCH).as_deref() != Some("1") {
        return Ok(json!({"outcome":"switched_off"}));
    }
    let queue = worker::connector(&get)?;
    let dsn = get("POLIS_TOPIC_REPORT_READ_DATABASE_URL")
        .filter(|s| !s.is_empty())
        .ok_or("POLIS_TOPIC_REPORT_READ_DATABASE_URL is required")?;
    if get("QUEUE_DATABASE_URL").as_deref() == Some(&dsn) {
        return Err("blocs_requires_separate_read_login".into());
    }
    let reader = worker::connector(&|k| match k {
        "QUEUE_DATABASE_URL" => Some(dsn.clone()),
        "POLIS_JOBS_PASSWORD_FILE" => get("POLIS_TOPIC_REPORT_READ_PASSWORD_FILE"),
        _ => get(k),
    })?;
    let (source, embeddings, capture_guard) = {
        let mut db = queue
            .connect_bounded(Instant::now() + LIMIT, Duration::from_secs(2))
            .map_err(bad)?;
        if !report::try_capture_lock(&mut db)? {
            return Ok(json!({"outcome":"refused","reason":"A report capture is already active."}));
        }
        let (source, embeddings) = source(&mut db, env, job, zid)?;
        (source, embeddings, db)
    };
    let inputs = {
        let mut db = reader
            .connect_bounded(Instant::now() + LIMIT, Duration::from_secs(2))
            .map_err(bad)?;
        capture(&mut db, zid, math_env, source, embeddings)?
    };
    drop(capture_guard);
    let spec = specification(env, zid, &inputs)?;
    let mut db = queue
        .connect_bounded(Instant::now() + LIMIT, Duration::from_secs(2))
        .map_err(bad)?;
    admit(&mut db, true, &spec, &code_digest())
}
