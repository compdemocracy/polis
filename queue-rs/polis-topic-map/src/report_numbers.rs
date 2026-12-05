//! Numbers-only derived job. The atom is a bounded, immutable input snapshot
//! stored by digest in Postgres; the job configuration names that digest. The selector is the report contract's pure
//! calculation. Retries read that atom, never live votes or a file on a worker.
#[path = "../../polis-contracts/src/topic_report/mod.rs"]
pub mod contract;
#[path = "../../polis-contracts/src/votes.rs"]
pub mod votes;

use crate::{from_run, stored, worker};
use contract::{
    CommentInput, Conversation, GroupInput, Inputs, MathResult, Representative, Rule, Run,
    TopicInput, Votes,
};
use postgres::{Client, IsolationLevel};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use votes::{StorageConvention, VoteChoice};

pub const SWITCH: &str = "POLIS_JOBS_TOPIC_REPORT_NUMBERS";
pub const OPERATION: &str = "topic_report_numbers";
pub const FAMILY: &str = "Delphi_TopicReport";
pub const ATOM_SCHEMA: &str = "polis-topic-report.inputs/1";
pub const MAX_ATOM_BYTES: usize = 524_288;
const MAX_ROWS: usize = 1_000_000;
const LIMIT: Duration = Duration::from_secs(30);

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
/// The sources that determine the stored numbers, including the contract and
/// vote boundary. This is recorded as the admitted job's code identity.
pub fn code_digest() -> String {
    let mut hasher = Sha256::new();
    for bytes in [
        include_bytes!("report_numbers.rs").as_slice(),
        include_bytes!("../../polis-contracts/src/topic_report/mod.rs").as_slice(),
        include_bytes!("../../polis-contracts/src/topic_report/numbers.rs").as_slice(),
        include_bytes!("../../polis-contracts/src/votes.rs").as_slice(),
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
    contract::numbers::work_out(inputs, &Rule::PRODUCT).map_err(bad)?;
    Ok(spec)
}

fn specification_unchecked(env: &str, zid: i32, inputs: &Inputs) -> Result<Value, String> {
    let wire = format!(
        "{{\"schema\":\"{ATOM_SCHEMA}\",\"inputs\":{}}}",
        serde_json::to_string(inputs).map_err(bad)?
    );
    if wire.len() > MAX_ATOM_BYTES {
        return Err("report_atom_too_large".into());
    }
    let digest = sha(wire.as_bytes());
    let key = sha(serde_json::to_string(&json!({
        "operation": OPERATION, "version": 1, "env": env, "zid": zid,
        "source": inputs.run.job_id, "atom_sha256": digest,
    }))
    .map_err(bad)?
    .as_bytes());
    Ok(
        json!({"schema": crate::derived::SPEC_SCHEMA, "operation": OPERATION,
        "version": 1, "env": env, "key": key,
        "source": {"job_id": inputs.run.job_id, "conversation_id": zid},
        "atom": {"schema": ATOM_SCHEMA, "sha256": digest, "wire": wire}}),
    )
}

/// The graph's only writer: the existing derived admission function links the
/// source run and atom in one transaction. Launch limits are cooperative: all
/// callers of this entry point serialize on report-only transaction locks.
/// Direct SQL admission is not covered. No publication or worker is enabled.
pub fn admit(
    client: &mut Client,
    enabled: bool,
    spec: &Value,
    code: &str,
) -> Result<Value, String> {
    if !enabled {
        return Ok(json!({"outcome": "switched_off"}));
    }
    let env = spec["env"].as_str().ok_or("report_env")?;
    let zid = i32::try_from(
        spec["source"]["conversation_id"]
            .as_i64()
            .ok_or("report_conversation")?,
    )
    .map_err(bad)?;
    let inputs = atom(spec, env, zid)?;
    let key = spec["key"].as_str().ok_or("report_key")?;
    let mut stored_spec = spec.clone();
    let atom_wire = stored_spec["atom"]
        .as_object_mut()
        .ok_or("report_atom_missing")?
        .remove("wire")
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or("report_atom_missing")?;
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
            "SELECT public.pd_topic_report_admit($1,$2,$3::text::uuid,$4,$5::text::jsonb,$6,$7)",
            &[
                &env,
                &key,
                &inputs.run.job_id,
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
    let wire = spec["atom"]["wire"].as_str().ok_or("report_atom_missing")?;
    if wire.len() > MAX_ATOM_BYTES
        || spec["atom"]["schema"] != ATOM_SCHEMA
        || spec["atom"]["sha256"] != sha(wire.as_bytes())
    {
        return Err("report_atom_digest".into());
    }
    let envelope: Value = serde_json::from_str(wire).map_err(bad)?;
    if envelope["schema"] != ATOM_SCHEMA || envelope.as_object().is_none_or(|o| o.len() != 2) {
        return Err("report_atom_schema".into());
    }
    let inputs: Inputs = serde_json::from_value(envelope["inputs"].clone()).map_err(bad)?;
    if specification_unchecked(env, zid, &inputs)? != *spec {
        return Err("report_atom_binding".into());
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
    let record = record.ok_or("report_job_missing")?;
    let spec = &record["config_effective"]["derived"];
    if spec["operation"] != OPERATION {
        return Ok(None);
    }
    let zid = i32::try_from(record["zid"].as_i64().ok_or("report_conversation")?).map_err(bad)?;
    if record["job_id"] != job
        || record["config_effective"]["result_scope"]
            != format!("derived:{}", spec["key"].as_str().unwrap_or_default())
    {
        return Err("report_job_binding".into());
    }
    let wire: Option<String> = client
        .query_one(
            "SELECT public.pd_topic_report_atom($1,$2::text::uuid)",
            &[&env, &job],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    let mut hydrated = spec.clone();
    hydrated["atom"]["wire"] = json!(wire.ok_or("report_atom_missing")?);
    Ok(Some((zid, atom(&hydrated, env, zid)?)))
}

/// Two codec rows: the checked numbers document and its bytes' digest. The
/// outer job id belongs to the producing job; report.run names the topic run.
pub fn select(inputs: &Inputs, zid: i32, job: &str) -> Result<String, String> {
    let report = contract::numbers::work_out(inputs, &Rule::PRODUCT).map_err(bad)?;
    let document = serde_json::to_string(&report).map_err(bad)?;
    let mut wire = format!(
        "{{\"codec\":\"delphi-storage-codec/1\",\"family\":\"{FAMILY}\",\"key\":[\"conversation_id\",\"part\"]}}\n"
    );
    for (part, body) in [
        ("document", document.as_str()),
        ("sha256", sha(document.as_bytes()).as_str()),
    ] {
        // Use the frozen codec's string encoder (including control characters).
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
                .iter()
                .map(|(k, v)| format!("\"{k}\":{v}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        if row.len() > stored::ROW_LIMIT {
            return Err("report_document_too_large".into());
        }
        wire.push_str(&row);
        wire.push('\n');
    }
    Ok(wire)
}

/// Decode math membership, never its older group-vote counts. The base ids
/// index bidToPid; group ids are the explicit ids in group-clusters.
pub fn groups(
    main: &Value,
    mapping: &Value,
) -> Result<(Vec<GroupInput>, BTreeMap<i32, usize>), String> {
    let bases = main["base-clusters"]["id"]
        .as_array()
        .ok_or("report_base_clusters")?;
    let pids = mapping["bidToPid"].as_array().ok_or("report_membership")?;
    if bases.len() != pids.len() {
        return Err("report_membership_shape".into());
    }
    let mut by_base = BTreeMap::new();
    let mut all_pids = BTreeSet::new();
    for (base, pids) in bases.iter().zip(pids) {
        let base = base.as_i64().ok_or("report_base_id")?;
        let mut members = Vec::new();
        for pid in pids.as_array().ok_or("report_membership")? {
            let pid = i32::try_from(pid.as_i64().ok_or("report_pid")?).map_err(bad)?;
            if !all_pids.insert(pid) {
                return Err("report_duplicate_pid".into());
            }
            members.push(pid);
        }
        if by_base.insert(base, members).is_some() {
            return Err("report_duplicate_base".into());
        }
    }
    let mut ordered = BTreeMap::new();
    for g in main["group-clusters"].as_array().ok_or("report_groups")? {
        let id = u32::try_from(g["id"].as_u64().ok_or("report_group_id")?).map_err(bad)?;
        if ordered.insert(id, g).is_some() {
            return Err("report_duplicate_group".into());
        }
    }
    let mut groups = Vec::new();
    let mut membership = BTreeMap::new();
    for (id, g) in ordered {
        let mut n = 0;
        for base in g["members"].as_array().ok_or("report_group_members")? {
            for pid in by_base
                .get(&base.as_i64().ok_or("report_base_id")?)
                .ok_or("report_unknown_base")?
            {
                if membership.insert(*pid, groups.len()).is_some() {
                    return Err("report_duplicate_member".into());
                }
                n += 1;
            }
        }
        let mut representative = Vec::new();
        for r in main["repness"][id.to_string()]
            .as_array()
            .ok_or("report_repness")?
        {
            representative.push(Representative {
                comment: i32::try_from(r["tid"].as_i64().ok_or("report_repness_tid")?)
                    .map_err(bad)?,
                by: serde_json::from_value(r["repful-for"].clone()).map_err(bad)?,
            });
        }
        groups.push(GroupInput {
            id,
            members: n,
            representative,
        });
    }
    Ok((groups, membership))
}

fn count(v: &mut Votes, choice: VoteChoice) {
    match choice {
        VoteChoice::Agree => v.agree += 1,
        VoteChoice::Disagree => v.disagree += 1,
        VoteChoice::Pass => v.pass += 1,
    }
}

/// One read-only snapshot on a dedicated connection, preferably to a replica.
/// Bounds apply before transferring documents and to every statement and the
/// entire connection. Only ACCESS SHARE is taken, never a participation lock.
/// The caller closes this connection before admission or computation.
pub fn capture(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    run: Run,
    topics: Vec<TopicInput>,
) -> Result<Inputs, String> {
    capture_inner(client, zid, math_env, run, topics, false, || {}).map(|c| c.inputs)
}

/// Test interleaving after the snapshot is fixed and before votes are read.
#[cfg(feature = "db-tests")]
pub fn capture_after_snapshot(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    run: Run,
    topics: Vec<TopicInput>,
    after_snapshot: impl FnOnce(),
) -> Result<Inputs, String> {
    capture_inner(client, zid, math_env, run, topics, false, after_snapshot).map(|c| c.inputs)
}

/// Extra private snapshot material used by analyses that need joint votes.
/// The report path neither retains nor serializes these rows.
pub struct SparseCapture {
    pub inputs: Inputs,
    pub voters: BTreeSet<i32>,
    pub votes: BTreeMap<(i32, i32), VoteChoice>,
    pub membership: BTreeMap<i32, usize>,
    pub math_geometry: Value,
}

pub fn capture_sparse(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    run: Run,
    topics: Vec<TopicInput>,
) -> Result<SparseCapture, String> {
    capture_inner(client, zid, math_env, run, topics, true, || {})
}

#[cfg(feature = "db-tests")]
pub fn capture_sparse_after_snapshot(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    run: Run,
    topics: Vec<TopicInput>,
    after_snapshot: impl FnOnce(),
) -> Result<SparseCapture, String> {
    capture_inner(client, zid, math_env, run, topics, true, after_snapshot)
}

#[allow(clippy::too_many_arguments)]
fn capture_inner(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    run: Run,
    topics: Vec<TopicInput>,
    sparse: bool,
    after_snapshot: impl FnOnce(),
) -> Result<SparseCapture, String> {
    client.set_deadline(Some(Instant::now() + LIMIT));
    client.set_io_timeout(Some(Duration::from_secs(2)));
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(bad)?;
    tx.batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='200ms'; SET LOCAL idle_in_transaction_session_timeout='30s'").map_err(bad)?;
    let cv = tx.query_one("SELECT coalesce(topic,''), coalesce(strict_moderation,false), floor(extract(epoch FROM transaction_timestamp())*1000)::bigint FROM public.conversations WHERE zid=$1", &[&zid]).map_err(bad)?;
    let strict: bool = cv.try_get(1).map_err(bad)?;
    after_snapshot();
    let row = tx.query_one("SELECT m.math_tick, b.math_tick, CASE WHEN octet_length(m.data::text)<=4194304 THEN m.data::text END, CASE WHEN octet_length(b.data::text)<=4194304 THEN b.data::text END FROM public.math_main m JOIN public.math_bidtopid b USING(zid,math_env) WHERE m.zid=$1 AND m.math_env=$2", &[&zid,&math_env]).map_err(bad)?;
    let tick: i64 = row.try_get(0).map_err(bad)?;
    if row.try_get::<_, i64>(1).map_err(bad)? != tick {
        return Err("report_math_incoherent".into());
    }
    let main: Value = serde_json::from_str(
        &row.try_get::<_, Option<String>>(2)
            .map_err(bad)?
            .ok_or("report_math_size")?,
    )
    .map_err(bad)?;
    let mapping: Value = serde_json::from_str(
        &row.try_get::<_, Option<String>>(3)
            .map_err(bad)?
            .ok_or("report_math_size")?,
    )
    .map_err(bad)?;
    let (mut groups, membership) = groups(&main, &mapping)?;
    let mut counts = contract::CommentCounts::default();
    let mut comments = BTreeMap::new();
    let rows = tx.query("SELECT tid, CASE WHEN octet_length(txt)<=65536 AND sum(octet_length(txt)) OVER ()<=524288 THEN txt END, active, velocity::float8, mod::bigint FROM public.comments WHERE zid=$1 ORDER BY tid LIMIT 10001", &[&zid]).map_err(bad)?;
    if rows.len() > 10000 {
        return Err("report_comments_bound".into());
    }
    for row in rows {
        counts.submitted += 1;
        let moderation: i64 = row.try_get(4).map_err(bad)?;
        // Reuse the participation selection rule, including strict moderation.
        let visible = polis_queue_adapter::jobs::inputs::contract::participant_visible(
            row.try_get(2).map_err(bad)?,
            row.try_get(3).map_err(bad)?,
            moderation,
            strict,
        );
        if !polis_queue_adapter::jobs::inputs::contract::all_but_moderated_out(
            true, 1.0, moderation, strict,
        ) {
            counts.moderated_out += 1;
        }
        if strict && moderation == 0 {
            counts.waiting += 1;
        }
        let id = row.try_get(0).map_err(bad)?;
        if visible {
            if comments
                .len()
                .saturating_add(1)
                .saturating_mul(groups.len())
                > MAX_ATOM_BYTES / 32
            {
                return Err("report_group_counts_bound".into());
            }
            comments.insert(
                id,
                CommentInput {
                    id,
                    text: row
                        .try_get::<_, Option<String>>(1)
                        .map_err(bad)?
                        .ok_or("report_comment_size")?,
                    votes: Votes::default(),
                    important: 0,
                    groups: vec![Votes::default(); groups.len()],
                },
            );
        }
    }
    // Read each latest (participant, comment) once. Equal timestamps prefer
    // an importance mark as the importance route does; disagreeing choices at
    // the same timestamp are refused below instead of guessed from a sign.
    let rows = tx.query("SELECT pid,tid,created,vote::integer,high_priority FROM (SELECT pid,tid,created,vote,high_priority, dense_rank() OVER (PARTITION BY pid,tid ORDER BY created DESC NULLS LAST, high_priority DESC) AS rank FROM public.votes WHERE zid=$1) v WHERE rank=1 ORDER BY pid,tid LIMIT 1000001", &[&zid]).map_err(bad)?;
    if rows.len() > MAX_ROWS {
        return Err("report_votes_bound".into());
    }
    let mut seen = BTreeMap::new();
    let mut voters = BTreeSet::new();
    for row in rows {
        let (pid, tid): (i32, i32) = (row.try_get(0).map_err(bad)?, row.try_get(1).map_err(bad)?);
        let choice = StorageConvention::CURRENT
            .decode(row.try_get(3).map_err(bad)?)
            .ok_or("report_vote_invalid")?;
        let important: bool = row.try_get(4).map_err(bad)?;
        if let Some(previous) = seen.insert((pid, tid), choice) {
            if previous != choice {
                return Err("report_vote_ambiguous".into());
            }
            continue;
        }
        voters.insert(pid);
        if let Some(c) = comments.get_mut(&tid) {
            count(&mut c.votes, choice);
            c.important += u32::from(important);
            if let Some(group) = membership.get(&pid) {
                count(&mut c.groups[*group], choice);
            }
        }
    }
    let times = tx
        .query_one(
            "SELECT min(created),max(created),count(zid) FROM public.votes WHERE zid=$1",
            &[&zid],
        )
        .map_err(bad)?;
    let time = |index| -> Result<Option<u64>, String> {
        times
            .try_get::<_, Option<i64>>(index)
            .map_err(bad)?
            .map(|v| u64::try_from(v).map_err(bad))
            .transpose()
    };
    for group in &mut groups {
        group
            .representative
            .retain(|r| comments.contains_key(&r.comment));
    }
    let topics = topics
        .into_iter()
        .filter_map(|mut t| {
            t.comments.retain(|id| comments.contains_key(id));
            (!t.comments.is_empty()).then_some(t)
        })
        .collect();
    let inputs = Inputs {
        run,
        read_at_ms: u64::try_from(cv.try_get::<_, i64>(2).map_err(bad)?).map_err(bad)?,
        math: Some(MathResult {
            env: math_env.into(),
            tick: u64::try_from(tick).map_err(bad)?,
        }),
        freshness: Some(contract::Freshness {
            vote_count: u64::try_from(times.try_get::<_, i64>(2).map_err(bad)?).map_err(bad)?,
            comment_count: u64::from(counts.submitted),
            newest_vote_created_ms: time(1)?,
        }),
        conversation: Conversation {
            title: cv.try_get(0).map_err(bad)?,
            participants: u32::try_from(voters.len()).map_err(bad)?,
            comments: counts,
            first_vote_ms: time(0)?,
            last_vote_ms: time(1)?,
        },
        groups,
        comments: comments.into_values().collect(),
        topics,
    };
    tx.commit().map_err(bad)?;
    let visible: BTreeSet<_> = inputs.comments.iter().map(|c| c.id).collect();
    let votes = if sparse {
        seen.into_iter()
            .filter(|((_, tid), _)| visible.contains(tid))
            .collect()
    } else {
        BTreeMap::new()
    };
    Ok(SparseCapture {
        inputs,
        voters: if sparse { voters } else { BTreeSet::new() },
        votes,
        membership: if sparse { membership } else { BTreeMap::new() },
        math_geometry: if sparse { main } else { Value::Null },
    })
}

/// Read a source's stored map through the queue reader, with its digest and
/// identity checked. The report never depends on a file from a previous run.
pub fn source(
    client: &mut Client,
    env: &str,
    job: &str,
    zid: i32,
) -> Result<(Run, Vec<TopicInput>), String> {
    let (plan, map) = source_map(client, env, job, zid)?;
    topics_from_map(&map, job, plan.run.selection)
}

pub fn source_map(
    client: &mut Client,
    env: &str,
    job: &str,
    zid: i32,
) -> Result<(from_run::Plan, Value), String> {
    client.set_deadline(Some(Instant::now() + LIMIT));
    client.set_io_timeout(Some(Duration::from_secs(2)));
    client
        .batch_execute("SET statement_timeout='2s'; SET lock_timeout='200ms'")
        .map_err(bad)?;
    let record: Option<Value> = client
        .query_one("SELECT pd_run_record($1,$2::text::uuid)", &[&env, &job])
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    let plan = from_run::plan(env, job, &record.ok_or("report_source_missing")?)?;
    if plan.run.conversation_id != i64::from(zid) {
        return Err("report_source_conversation".into());
    }
    let f = plan.stored.as_ref().ok_or("report_source_map_missing")?;
    let value: Option<Value> = client
        .query_one(
            "WITH source AS MATERIALIZED (SELECT pd_result_artifact_wire($1,$2::text::uuid,$3) AS w) SELECT CASE WHEN octet_length(w::text)<=8388608 THEN w END FROM source",
            &[&env, &f.artifact_id, &stored::FAMILY],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)?;
    let value = value.ok_or("report_map_size")?;
    let wire = value["wire"].as_str().ok_or("report_map_missing")?;
    if wire.len() > (8 << 20) || sha(wire.as_bytes()) != f.sha256 || value["batch_id"] != f.batch_id
    {
        return Err("report_map_digest".into());
    }
    let rows: Vec<Value> = wire
        .lines()
        .skip(1)
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(bad)?;
    let documents: Vec<_> = rows
        .iter()
        .filter(|r| r["part"]["S"] == "document")
        .collect();
    if documents.len() != 1 {
        return Err("report_map_document".into());
    }
    let row = documents[0];
    let conversation = zid.to_string();
    if row["conversation_id"]["S"] != conversation.as_str() || row["job_id"]["S"] != job {
        return Err("report_map_binding".into());
    }
    let map = serde_json::from_str::<Value>(row["body"]["S"].as_str().ok_or("report_map_body")?)
        .map_err(bad)?;
    Ok((plan, map))
}

pub fn topics_from_map(
    map: &Value,
    job: &str,
    selection: Option<String>,
) -> Result<(Run, Vec<TopicInput>), String> {
    if map["schema"] != "polis-topic-map/1" || map["run"]["jobId"] != job {
        return Err("report_map_binding".into());
    }
    let ids = map["points"]["id"].as_array().ok_or("report_map_ids")?;
    let layers = map["points"]["topic"]
        .as_array()
        .ok_or("report_map_layers")?;
    let mut topics = Vec::new();
    for (index, t) in map["topics"]
        .as_array()
        .ok_or("report_map_topics")?
        .iter()
        .enumerate()
    {
        let level = u32::try_from(t["level"].as_u64().ok_or("report_map_level")?).map_err(bad)?;
        let row = layers
            .get(level as usize)
            .and_then(Value::as_array)
            .ok_or("report_map_layer")?;
        if row.len() != ids.len() {
            return Err("report_map_shape".into());
        }
        let mut comments = Vec::new();
        for (id, assigned) in ids.iter().zip(row) {
            if assigned.as_u64() == Some(index as u64) {
                comments.push(i32::try_from(id.as_i64().ok_or("report_map_tid")?).map_err(bad)?);
            }
        }
        comments.sort_unstable();
        topics.push(TopicInput {
            level,
            cluster: u32::try_from(t["cluster"].as_u64().ok_or("report_map_cluster")?)
                .map_err(bad)?,
            name: t["name"].as_str().ok_or("report_map_name")?.into(),
            comments,
        });
    }
    let optional = |key: &str| map["run"][key].as_str().map(str::to_owned);
    Ok((
        Run {
            job_id: job.into(),
            created_at: optional("createdAt"),
            topic_model: optional("topicModel"),
            selection,
        },
        topics,
    ))
}

/// Serialize launch captures across both report operations. The session owns
/// only this analysis lock; it uses no participation connection or row lock.
/// Drop the client immediately after capture, before any pure computation.
pub fn try_capture_lock(client: &mut Client) -> Result<bool, String> {
    client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtextextended('[\"pd:report:capture\"]',0))",
            &[],
        )
        .map_err(bad)?
        .try_get(0)
        .map_err(bad)
}

/// Command is inert before reading settings or opening either connection unless
/// its switch is exactly 1. The read login is never the queue login fallback.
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
    let read_dsn = get("POLIS_TOPIC_REPORT_READ_DATABASE_URL")
        .filter(|s| !s.is_empty())
        .ok_or("POLIS_TOPIC_REPORT_READ_DATABASE_URL is required")?;
    if get("QUEUE_DATABASE_URL").as_deref() == Some(&read_dsn) {
        return Err("report_requires_separate_read_login".into());
    }
    let reader = worker::connector(&|k| match k {
        "QUEUE_DATABASE_URL" => Some(read_dsn.clone()),
        "POLIS_JOBS_PASSWORD_FILE" => get("POLIS_TOPIC_REPORT_READ_PASSWORD_FILE"),
        _ => get(k),
    })?;
    let (run, topics, capture_guard) = {
        let mut db = queue
            .connect_bounded(Instant::now() + LIMIT, Duration::from_secs(2))
            .map_err(bad)?;
        if !try_capture_lock(&mut db)? {
            return Ok(json!({"outcome":"refused","reason":"A report capture is already active."}));
        }
        let (run, topics) = source(&mut db, env, job, zid)?;
        (run, topics, db)
    };
    let inputs = {
        let mut db = reader
            .connect_bounded(Instant::now() + LIMIT, Duration::from_secs(2))
            .map_err(bad)?;
        capture(&mut db, zid, math_env, run, topics)?
    };
    drop(capture_guard);
    let spec = specification(env, zid, &inputs)?;
    let code = code_digest();
    let mut db = queue
        .connect_bounded(Instant::now() + LIMIT, Duration::from_secs(2))
        .map_err(bad)?;
    db.batch_execute("SET statement_timeout='2s'; SET lock_timeout='200ms'")
        .map_err(bad)?;
    admit(&mut db, true, &spec, &code)
}
