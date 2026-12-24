//! One finished Python topic run, read from Postgres and rebuilt as the
//! comparison program's request directory, or the one reason it cannot be.
//!
//! Every input is read from rows the job system already writes, and each is
//! held to a digest Postgres or Python recorded for it before it is written
//! out:
//!
//! 1. The run and its attempt: `pd_run_record` (migration 000041). The job
//!    succeeded, is a full pipeline run of the listed conversation that the
//!    Postgres writer stored, under one of the three comment rules and its
//!    own result scope, names no other run (`names_of`), and its last
//!    attempt succeeded. The attempt is the
//!    result batch (`delphi_result_batches.batch_id` is the attempt id).
//! 2. The stored families: the run record lists every family of the batch
//!    with its SHA-256 and row count, so the batch's seal is computed again
//!    here (`pd_result_seal_internal`, 000028:134) and must be the seal
//!    `pd_result_artifact_wire` (000028:198) gives beside each of the five
//!    families the program reads, and the `results` of the sealed manifest.
//!    Each family's codec file is held to its SHA-256 and must be this
//!    batch's, never an earlier run's.
//! 3. The attempt's stored output: `pq_attempt_logs` (000023:632), every
//!    page from the first line, with no line missing and no truncation
//!    marker: the sealed manifest (the line whose SHA-256 is the job's
//!    `output_manifest_digest`), the step lines and Python's receipt.
//! 4. The vectors: the attempt's own closed embedding set
//!    (`pd_embedding_set`, 000038:204) and its rows (`pd_embedding_rows`,
//!    000038:227, by binary COPY), held to the set's digest, and written as
//!    the spool the job daemon writes. A set holds every row stored for the
//!    conversation and model, and a row stored first by an earlier run keeps
//!    that run's vector (`pd_embedding_put`, `ON CONFLICT DO NOTHING`,
//!    000038:166), so the set's digest proves the rows, not that they are
//!    the vectors Python laid out. That proof is the receipt: the manifest
//!    Python wrote is the sealed manifest without `results` and with its two
//!    spool descriptors, so it is written again here with the families'
//!    digests and the rebuilt spool's, as Python writes it, and its length
//!    and SHA-256 must be the receipt's. Otherwise nothing is written.
//! 5. The texts: `comments.txt` by conversation and comment id for every id
//!    in the spool, with the text login. Only a text whose SHA-256 is the one
//!    stored beside its vector is written: a text edited since the run (or
//!    otherwise not the run's own bytes) is withheld, so the program finds it
//!    missing and says `text_missing` for the stages that need the texts,
//!    while the stages that do not are compared as before.
//!
//! A run whose own `evoc` step line says it fell back (EVoC failed and
//! Python clustered with KMeans) has its tree count withheld (`null`: its
//! layers did not come from a forest), so the layers are `not_compared`
//! (`tree_count_null`) and the map is compared as before; the request also
//! says `python_fell_back`, which the program reports. A run whose `evoc`
//! step lines disagree about it, one of them saying it fell back, is not
//! known to have fallen back or not: its tree count is withheld as
//! `unreadable` (`tree_count_unreadable`: the layers are not compared), the
//! request says nothing of a fallback, and the run's line says
//! `python_fell_back: null`.

use crate::shared::request::Identity;
use crate::steps::{self, Fact, ReceiptRefusal, StepRefusal};
use crate::strict::{self, Bad};
use polis_queue_adapter::jobs::embedding;
use polis_queue_adapter::jobs::names_of;
use postgres::Transaction;
use postgres::types::ToSql;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;

/// The request's schema and file, the program's: one definition with the
/// runner, which reads them ([`crate::shared::request`]).
pub use crate::shared::request::{REQUEST_FILE, REQUEST_SCHEMA};
pub const COMMENTS_FILE: &str = "inputs/comments.json";
pub const MANIFEST_FILE: &str = "output-manifest.json";
pub const SPOOL_FILE: &str = "embeddings.spool";
/// The program's two limits, as the job daemon gives them.
pub const TIME_LIMIT_MS: u64 = 120_000;
pub const MEMORY_LIMIT_BYTES: u64 = 1 << 30;
/// The two count sources the request names.
pub const COUNT_SOURCE: &str = "umap_step";
pub const TREES_SOURCE: &str = "evoc_step";
/// The five stored families the program reads.
pub const FAMILIES: [&str; 5] = [
    "Delphi_UMAPConversationConfig",
    "Delphi_CommentHierarchicalClusterAssignments",
    "Delphi_UMAPGraph",
    "Delphi_CommentClustersStructureKeywords",
    "Delphi_CommentClustersFeatures",
];
/// The embedding models of the release (000038:57, 000046:27), the default
/// list a run's set is looked for under.
pub const MODELS: [&str; 2] = [
    embedding::MODEL_MINILM,
    "ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384",
];
/// The stored output is read in pages of this many lines (the function's own
/// most), at most this many pages and this many bytes.
const LOG_PAGE: i32 = 1_000;
const LOG_PAGES: usize = 1_000;
const LOG_BYTES: usize = 536_870_912;

/// Why a run is not compared: one fixed word each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    RunRecordMissing,
    RunRecordUnreadable,
    OtherConversation,
    RunUnfinished,
    NotFullPipeline,
    NamedRun,
    RuleUnknown,
    ScopeMismatch,
    AttemptUnsuccessful,
    ManifestMissing,
    ManifestUnreadable,
    NotPostgresWriter,
    ManifestMismatch,
    FamilyMissing,
    FamilyNotOwn,
    FamilyUnreadable,
    SealMismatch,
    LogGap,
    LogTruncated,
    LogOverBound,
    StepIdentity,
    DuplicateKey,
    ReceiptMissing,
    ReceiptAmbiguous,
    EmbeddingSetMissing,
    EmbeddingSetNotOwn,
    EmbeddingSetAmbiguous,
    EmbeddingSetUnreadable,
    AboveMaxComments,
    EmbeddingDigestMismatch,
    ManifestUnprovable,
    ReceiptMismatch,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::RunRecordMissing => "run_record_missing",
            Reason::RunRecordUnreadable => "run_record_unreadable",
            Reason::OtherConversation => "other_conversation",
            Reason::RunUnfinished => "run_unfinished",
            Reason::NotFullPipeline => "not_full_pipeline",
            Reason::NamedRun => "named_run",
            Reason::RuleUnknown => "rule_unknown",
            Reason::ScopeMismatch => "scope_mismatch",
            Reason::AttemptUnsuccessful => "attempt_unsuccessful",
            Reason::ManifestMissing => "manifest_missing",
            Reason::ManifestUnreadable => "manifest_unreadable",
            Reason::NotPostgresWriter => "not_postgres_writer",
            Reason::ManifestMismatch => "manifest_mismatch",
            Reason::FamilyMissing => "family_missing",
            Reason::FamilyNotOwn => "family_not_own",
            Reason::FamilyUnreadable => "family_unreadable",
            Reason::SealMismatch => "seal_mismatch",
            Reason::LogGap => "log_gap",
            Reason::LogTruncated => "log_truncated",
            Reason::LogOverBound => "log_over_bound",
            Reason::StepIdentity => "step_identity",
            Reason::DuplicateKey => "duplicate_key",
            Reason::ReceiptMissing => "receipt_missing",
            Reason::ReceiptAmbiguous => "receipt_ambiguous",
            Reason::EmbeddingSetMissing => "embedding_set_missing",
            Reason::EmbeddingSetNotOwn => "embedding_set_not_own",
            Reason::EmbeddingSetAmbiguous => "embedding_set_ambiguous",
            Reason::EmbeddingSetUnreadable => "embedding_set_unreadable",
            Reason::AboveMaxComments => "above_max_comments",
            Reason::EmbeddingDigestMismatch => "embedding_digest_mismatch",
            Reason::ManifestUnprovable => "manifest_unprovable",
            Reason::ReceiptMismatch => "receipt_mismatch",
        }
    }
}

/// One run the query selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub job_id: String,
    pub zid: i32,
    pub scope_key: Option<String>,
}

/// A rebuilt request directory, not yet written: each file's path inside
/// the directory and its bytes.
#[derive(Debug, Clone)]
pub struct Built {
    pub attempt_id: String,
    pub files: Vec<(String, Vec<u8>)>,
    /// The spool's rows, how many of their texts the text login read with
    /// the SHA-256 stored beside the vector (each written), and how many it
    /// read with another (each withheld).
    pub texts_total: usize,
    pub texts_bound: usize,
    pub texts_withheld: usize,
    /// What the run's own step lines say of a fallback: `Some(true)` it fell
    /// back, `Some(false)` it did not, none when they do not say or
    /// disagree.
    pub python_fell_back: Option<bool>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A word the reader puts inside an SQL literal: refused unless it is made
/// only of the characters an environment or a model name uses.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/@+".contains(&b))
}

/// The completed full pipeline runs of the listed conversations in `env`,
/// oldest first.
pub fn select(tx: &mut Transaction<'_>, env: &str, zids: &[i32]) -> anyhow::Result<Vec<Selected>> {
    let ids: Vec<String> = zids.iter().map(i32::to_string).collect();
    let rows = tx.query(
        "SELECT job_id, conversation_id::integer, scope_key FROM public.delphi_result_jobs \
         WHERE env = $1 AND conversation_id = ANY($2) AND job_type = 'full_pipeline' \
         AND status = 'COMPLETED' ORDER BY conversation_id::integer, created_at, job_id",
        &[&env, &ids],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(Selected {
            job_id: row.try_get(0)?,
            zid: row.try_get(1)?,
            scope_key: row.try_get(2)?,
        });
    }
    Ok(out)
}

/// A function's one value, as text (a jsonb read as its text), or None.
fn text_of(
    tx: &mut Transaction<'_>,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> anyhow::Result<Option<String>> {
    Ok(tx.query_one(sql, params)?.try_get::<_, Option<String>>(0)?)
}

/// A text parsed with no key named twice: the reason for a repeated key, or
/// `invalid` for anything else that is not one JSON value.
fn parsed(text: &str, invalid: Reason) -> Result<Value, Reason> {
    strict::parse(text).map_err(|bad| match bad {
        Bad::DuplicateKey => Reason::DuplicateKey,
        Bad::Invalid => invalid,
    })
}

macro_rules! check {
    ($cond:expr, $reason:expr) => {
        if !$cond {
            return Ok(Err($reason));
        }
    };
}

macro_rules! take {
    ($result:expr) => {
        match $result {
            Ok(v) => v,
            Err(reason) => return Ok(Err(reason)),
        }
    };
}

/// One of the run's own families, as the run record lists it.
#[derive(Debug, Clone)]
struct Own {
    family: String,
    sha256: String,
    row_count: u64,
}

/// The seal of a batch from its families (`pd_result_seal_internal`): the
/// SHA-256 of one `family:sha256:row_count` line per family, in byte order
/// of the names, joined by newlines.
fn seal_of(own: &[Own]) -> String {
    let mut sorted: Vec<&Own> = own.iter().collect();
    sorted.sort_by(|a, b| a.family.as_bytes().cmp(b.family.as_bytes()));
    let lines: Vec<String> = sorted
        .iter()
        .map(|f| format!("{}:{}:{}", f.family, f.sha256, f.row_count))
        .collect();
    sha256_hex(lines.join("\n").as_bytes())
}

fn recorded(fact: Fact, source: &str) -> (Value, Value, Value) {
    match fact {
        Fact::Recorded(n) => (json!(n), json!(source), Value::Null),
        Fact::Missing(word) => (Value::Null, Value::Null, json!(word)),
    }
}

/// The run's request directory, rebuilt, or the reason it is not compared.
/// An error is a failure of the database or of the reader itself, never a
/// property of the run.
pub fn read(
    queue: &mut Transaction<'_>,
    text: &mut Transaction<'_>,
    env: &str,
    run: &Selected,
    max_comments: usize,
    models: &[String],
) -> anyhow::Result<Result<Built, Reason>> {
    anyhow::ensure!(
        plain(env),
        "the environment name has characters the reader refuses"
    );
    let job = run.job_id.as_str();

    // 1. The run and its attempt.
    let record = match text_of(
        queue,
        "SELECT public.pd_run_record($1, $2::text::uuid)::text",
        &[&env, &job],
    )? {
        None => return Ok(Err(Reason::RunRecordMissing)),
        Some(t) => take!(parsed(&t, Reason::RunRecordUnreadable)),
    };
    check!(record["job_id"] == job, Reason::RunRecordMissing);
    check!(
        record["zid"].as_i64() == Some(i64::from(run.zid)),
        Reason::OtherConversation
    );
    check!(
        record["state"] == "succeeded" && record["status"] == "succeeded",
        Reason::RunUnfinished
    );
    check!(
        record["kind"] == "full_pipeline" && record["stage"] == "delphi_full_pipeline",
        Reason::NotFullPipeline
    );
    let config = &record["config_effective"];
    check!(
        config["names_of"].is_null() && config["naming"]["by"] != "model",
        Reason::NamedRun
    );
    check!(
        config["selection"]
            .as_str()
            .is_some_and(|s| names_of::SELECTIONS.contains(&s)),
        Reason::RuleUnknown
    );
    let Some(scope) = run.scope_key.as_deref() else {
        return Ok(Err(Reason::ScopeMismatch));
    };
    check!(
        config["result_backend"] == "postgres",
        Reason::NotPostgresWriter
    );
    check!(config["result_scope"] == scope, Reason::ScopeMismatch);
    let attempt = &record["attempt"];
    check!(
        attempt["outcome"] == "succeeded",
        Reason::AttemptUnsuccessful
    );
    let Some(attempt_id) = attempt["attempt_id"].as_str().map(str::to_owned) else {
        return Ok(Err(Reason::AttemptUnsuccessful));
    };
    let Some(run_id) = record["run_id"].as_str().map(str::to_owned) else {
        return Ok(Err(Reason::RunRecordUnreadable));
    };
    let Some(manifest_sha) = record["manifest_sha256"].as_str().map(str::to_owned) else {
        return Ok(Err(Reason::ManifestMissing));
    };
    check!(is_hex64(&manifest_sha), Reason::ManifestMissing);

    // 2. The batch's families, as the run record lists them.
    let Some(listed) = record["families"].as_array() else {
        return Ok(Err(Reason::RunRecordUnreadable));
    };
    let mut own: Vec<Own> = Vec::new();
    let mut artifact: Option<String> = None;
    for f in listed
        .iter()
        .filter(|f| f["batch_id"] == attempt_id.as_str())
    {
        check!(f["job_id"] == job, Reason::FamilyNotOwn);
        check!(f["scope"] == scope, Reason::ScopeMismatch);
        let (Some(family), Some(sha), Some(rows), Some(a)) = (
            f["family"].as_str(),
            f["content_sha256"].as_str(),
            f["row_count"].as_u64(),
            f["artifact_id"].as_str(),
        ) else {
            return Ok(Err(Reason::RunRecordUnreadable));
        };
        check!(is_hex64(sha), Reason::RunRecordUnreadable);
        check!(
            artifact.get_or_insert_with(|| a.to_owned()).as_str() == a,
            Reason::SealMismatch
        );
        own.push(Own {
            family: family.to_owned(),
            sha256: sha.to_owned(),
            row_count: rows,
        });
    }
    for family in FAMILIES {
        if own.iter().any(|o| o.family == family) {
            continue;
        }
        let elsewhere = listed.iter().any(|f| f["family"] == family);
        return Ok(Err(if elsewhere {
            Reason::FamilyNotOwn
        } else {
            Reason::FamilyMissing
        }));
    }
    let Some(artifact) = artifact else {
        return Ok(Err(Reason::FamilyMissing));
    };
    let seal = seal_of(&own);

    // 3. The attempt's stored output, every line from the first.
    let mut lines: Vec<(String, String)> = Vec::new();
    let mut next: i64 = 0;
    let mut bytes = 0usize;
    let mut after: Option<i64> = None;
    for page in 0.. {
        if page >= LOG_PAGES {
            return Ok(Err(Reason::LogOverBound));
        }
        let rows = queue.query(
            "SELECT seq, stream, line FROM public.pq_attempt_logs($1, $2::text::uuid, $3, $4)",
            &[&env, &attempt_id, &after, &LOG_PAGE],
        )?;
        let count = rows.len();
        for row in rows {
            let seq: i64 = row.try_get(0)?;
            check!(seq == next, Reason::LogGap);
            next += 1;
            let stream: String = row.try_get(1)?;
            let line: String = row.try_get(2)?;
            bytes += line.len();
            check!(bytes <= LOG_BYTES, Reason::LogOverBound);
            lines.push((stream, line));
        }
        if count < LOG_PAGE as usize {
            break;
        }
        after = Some(next - 1);
    }
    check!(
        lines.iter().all(|(stream, _)| stream != "truncated"),
        Reason::LogTruncated
    );
    let Some(sealed_text) = lines
        .iter()
        .rev()
        .find(|(stream, line)| stream == "manifest" && sha256_hex(line.as_bytes()) == manifest_sha)
        .map(|(_, line)| line.clone())
    else {
        return Ok(Err(Reason::ManifestMissing));
    };
    let sealed = take!(parsed(&sealed_text, Reason::ManifestUnreadable));
    check!(sealed.is_object(), Reason::ManifestUnreadable);
    check!(
        sealed["schema"] == "polis-jobs.output-manifest/2",
        Reason::NotPostgresWriter
    );
    check!(
        sealed["job_id"] == job
            && sealed["attempt_id"] == attempt_id.as_str()
            && sealed["outcome"] == "succeeded"
            && sealed["stage"] == "delphi_full_pipeline"
            && sealed.get("family_spool").is_none()
            && sealed.get("embedding_spool").is_none(),
        Reason::ManifestMismatch
    );
    if let Some(results) = sealed.get("results") {
        let mut names: Vec<&str> = own.iter().map(|o| o.family.as_str()).collect();
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        let expected = json!({"schema": "delphi-result-batch/1", "batch_id": attempt_id,
                              "sha256": seal, "families": names});
        check!(*results == expected, Reason::SealMismatch);
    }
    let step_lines: Vec<&str> = lines
        .iter()
        .filter(|(stream, _)| stream == "stdout")
        .filter_map(|(_, line)| line.strip_prefix(steps::STEP_PREFIX))
        .collect();
    let facts = match steps::facts(&step_lines, job, &attempt_id) {
        Ok(f) => f,
        Err(StepRefusal::Identity) => return Ok(Err(Reason::StepIdentity)),
        Err(StepRefusal::DuplicateKey) => return Ok(Err(Reason::DuplicateKey)),
    };
    let stderr: Vec<&str> = lines
        .iter()
        .filter(|(stream, _)| stream == "stderr")
        .map(|(_, line)| line.as_str())
        .collect();
    let receipt = match steps::receipt(&stderr) {
        Ok(r) => r,
        Err(ReceiptRefusal::Missing) => return Ok(Err(Reason::ReceiptMissing)),
        Err(ReceiptRefusal::Ambiguous) => return Ok(Err(Reason::ReceiptAmbiguous)),
    };

    // 4a. The attempt's own embedding set.
    let mut sets: Vec<(String, Value)> = Vec::new();
    let mut inherited = false;
    for model in models {
        anyhow::ensure!(
            plain(model),
            "an embedding model name has characters the reader refuses"
        );
        let Some(t) = text_of(
            queue,
            "SELECT public.pd_embedding_set($1, $2::text::uuid, $3)::text",
            &[&env, &artifact, model],
        )?
        else {
            continue;
        };
        let set = take!(parsed(&t, Reason::EmbeddingSetUnreadable));
        if set["batch_id"] == attempt_id.as_str() {
            sets.push((model.clone(), set));
        } else {
            inherited = true;
        }
    }
    let (model, set) = match sets.len() {
        0 if inherited => return Ok(Err(Reason::EmbeddingSetNotOwn)),
        0 => return Ok(Err(Reason::EmbeddingSetMissing)),
        1 => sets.remove(0),
        _ => return Ok(Err(Reason::EmbeddingSetAmbiguous)),
    };
    let (Some(dims), Some(rows), Some(set_sha)) = (
        set["dims"].as_u64().and_then(|d| u16::try_from(d).ok()),
        set["row_count"]
            .as_u64()
            .and_then(|r| usize::try_from(r).ok()),
        set["sha256"].as_str(),
    ) else {
        return Ok(Err(Reason::EmbeddingSetUnreadable));
    };
    check!(
        set["schema"] == "delphi-embedding-set/1"
            && set["zid"].as_i64() == Some(i64::from(run.zid))
            && set["model"] == model.as_str()
            && is_hex64(set_sha),
        Reason::EmbeddingSetUnreadable
    );
    check!(rows <= max_comments, Reason::AboveMaxComments);

    // 2b. The five families' codec files, each this batch's.
    let mut family_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut descriptors = Map::new();
    for family in FAMILIES {
        let Some(t) = text_of(
            queue,
            "SELECT public.pd_result_artifact_wire($1, $2::text::uuid, $3)::text",
            &[&env, &artifact, &family],
        )?
        else {
            return Ok(Err(Reason::FamilyMissing));
        };
        let got = take!(parsed(&t, Reason::FamilyUnreadable));
        let Some(listed) = own.iter().find(|o| o.family == family) else {
            return Ok(Err(Reason::FamilyMissing));
        };
        check!(
            got["batch_id"] == attempt_id.as_str() && got["sha256"] == listed.sha256.as_str(),
            Reason::FamilyNotOwn
        );
        check!(got["batch_sha256"] == seal.as_str(), Reason::SealMismatch);
        let Some(wire) = got["wire"].as_str() else {
            return Ok(Err(Reason::FamilyUnreadable));
        };
        check!(
            sha256_hex(wire.as_bytes()) == listed.sha256 && wire.ends_with('\n'),
            Reason::FamilyUnreadable
        );
        for line in wire[..wire.len() - 1].split('\n') {
            let row = take!(parsed(line, Reason::FamilyUnreadable));
            check!(row.is_object(), Reason::FamilyUnreadable);
        }
        let file = format!("{family}.jsonl");
        descriptors.insert(
            family.to_owned(),
            json!({"file": file, "sha256": listed.sha256}),
        );
        family_files.push((file, wire.as_bytes().to_vec()));
    }

    // 4b. The set's rows, held to its digest, written as the spool.
    let copy = format!(
        "COPY (SELECT tid, text_sha, embedding FROM public.pd_embedding_rows('{env}', \
         '{attempt}'::uuid, '{model}')) TO STDOUT (FORMAT binary)",
        attempt = uuid::Uuid::parse_str(&attempt_id)?,
    );
    let mut stream_bytes = Vec::new();
    queue
        .copy_out(copy.as_str())?
        .take(embedding::MAX_SPOOL_BYTES as u64 + 1)
        .read_to_end(&mut stream_bytes)?;
    let rebuilt = take!(
        embedding::set_from_copy_binary(&stream_bytes, &model, dims)
            .map_err(|_| Reason::EmbeddingSetUnreadable)
    );
    check!(
        rebuilt.content_sha == set_sha && rebuilt.rows.len() == rows,
        Reason::EmbeddingDigestMismatch
    );
    let spool = take!(
        embedding::write_spool(&model, dims, &rebuilt.rows)
            .map_err(|_| Reason::EmbeddingSetUnreadable)
    );
    let spool_sha = sha256_hex(&spool);

    // 4c. The manifest Python wrote, written again, against its receipt.
    let mut original = sealed.clone();
    let Some(object) = original.as_object_mut() else {
        return Ok(Err(Reason::ManifestUnreadable));
    };
    object.remove("results");
    let spools: Map<String, Value> = own
        .iter()
        .map(|o| {
            (
                o.family.clone(),
                json!({"file": format!("{}.jsonl", o.family), "sha256": o.sha256}),
            )
        })
        .collect();
    object.insert("family_spool".into(), Value::Object(spools));
    let embeddings = json!({"file": SPOOL_FILE, "sha256": spool_sha, "model": model,
                            "dims": dims, "rows": rebuilt.rows.len()});
    object.insert("embedding_spool".into(), embeddings.clone());
    let Some(python) = strict::python_canonical(&original) else {
        return Ok(Err(Reason::ManifestUnprovable));
    };
    check!(
        python.len() as u64 == receipt.bytes && sha256_hex(&python) == receipt.sha256,
        Reason::ReceiptMismatch
    );

    // 5. The texts, by conversation and comment id.
    let tids: Vec<i32> = rebuilt.rows.iter().map(|r| r.tid).collect();
    let found = text.query(
        "SELECT tid, txt FROM public.comments WHERE zid = $1 AND tid = ANY($2) ORDER BY tid",
        &[&run.zid, &tids],
    )?;
    let mut comments = Vec::with_capacity(found.len());
    let mut bound = 0usize;
    let mut withheld = 0usize;
    for row in found {
        let tid: i32 = row.try_get(0)?;
        let Some(txt) = row.try_get::<_, Option<String>>(1)? else {
            continue;
        };
        // Bytes that are not the run's own never go into the request.
        if !rebuilt
            .rows
            .binary_search_by_key(&tid, |r| r.tid)
            .is_ok_and(|at| rebuilt.rows[at].text_sha[..] == Sha256::digest(txt.as_bytes())[..])
        {
            withheld += 1;
            continue;
        }
        bound += 1;
        comments.push(json!({"tid": tid, "txt": txt, "zid": run.zid}));
    }
    let comments_bytes = serde_json::to_vec(&Value::Array(comments))?;

    // The request, as the job daemon writes one.
    let (n, n_source, n_missing) = recorded(facts.python_comments, COUNT_SOURCE);
    // A confirmed fallback's layers came from KMeans, not from a forest: its
    // tree count is withheld, so the layers are not compared with EVoC's.
    let fell_back = facts.fell_back == Some(true);
    let trees = if fell_back {
        Fact::Missing("null")
    } else if facts.fallback_claimed {
        // The lines disagree about a fallback: the count is disputed, and
        // withheld with the word for two lines that disagree.
        Fact::Missing("unreadable")
    } else {
        facts.evoc_trees
    };
    let (t, t_source, t_missing) = recorded(trees, TREES_SOURCE);
    // Its four ids under the names the runner reads them by.
    let identity = Identity {
        env: env.to_owned(),
        job_id: job.to_owned(),
        run_id,
        attempt_id: attempt_id.clone(),
    };
    let mut request = json!({
        "schema": REQUEST_SCHEMA,
        "embeddings": embeddings,
        "families": descriptors,
        "comments": {"file": COMMENTS_FILE, "sha256": sha256_hex(&comments_bytes)},
        "manifest": {"file": MANIFEST_FILE, "sha256": manifest_sha},
        "python_comments": n,
        "python_comments_source": n_source,
        "python_comments_missing": n_missing,
        "evoc_trees": t,
        "evoc_trees_source": t_source,
        "evoc_trees_missing": t_missing,
        "time_limit_ms": TIME_LIMIT_MS,
        "memory_limit_bytes": MEMORY_LIMIT_BYTES,
    });
    for (key, value) in identity.fields() {
        request[key] = json!(value);
    }
    if fell_back {
        request["python_fell_back"] = json!(true);
    }
    let mut files = vec![
        (REQUEST_FILE.to_owned(), request.to_string().into_bytes()),
        (SPOOL_FILE.to_owned(), spool),
        (COMMENTS_FILE.to_owned(), comments_bytes),
        (MANIFEST_FILE.to_owned(), sealed_text.into_bytes()),
    ];
    files.extend(family_files);
    Ok(Ok(Built {
        attempt_id,
        files,
        texts_total: rebuilt.rows.len(),
        texts_bound: bound,
        texts_withheld: withheld,
        python_fell_back: facts.fell_back,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seal_is_the_batch_s_digest_of_its_families_in_byte_order() {
        let own = |family: &str, sha: &str, rows| Own {
            family: family.into(),
            sha256: sha.into(),
            row_count: rows,
        };
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let families = [own("Delphi_b", &b, 2), own("Delphi_B", &a, 0)];
        let expected = sha256_hex(format!("Delphi_B:{a}:0\nDelphi_b:{b}:2").as_bytes());
        assert_eq!(seal_of(&families), expected);
    }

    #[test]
    fn only_plain_names_go_into_the_copy_statement() {
        assert!(plain("shadow-topic-map"));
        assert!(plain(MODELS[1]));
        assert!(!plain("x'); DROP"));
        assert!(!plain(""));
    }

    #[test]
    fn every_reason_is_its_own_word() {
        use std::collections::BTreeSet;
        let all = [
            Reason::RunRecordMissing,
            Reason::RunRecordUnreadable,
            Reason::OtherConversation,
            Reason::RunUnfinished,
            Reason::NotFullPipeline,
            Reason::NamedRun,
            Reason::RuleUnknown,
            Reason::ScopeMismatch,
            Reason::AttemptUnsuccessful,
            Reason::ManifestMissing,
            Reason::ManifestUnreadable,
            Reason::NotPostgresWriter,
            Reason::ManifestMismatch,
            Reason::FamilyMissing,
            Reason::FamilyNotOwn,
            Reason::FamilyUnreadable,
            Reason::SealMismatch,
            Reason::LogGap,
            Reason::LogTruncated,
            Reason::LogOverBound,
            Reason::StepIdentity,
            Reason::DuplicateKey,
            Reason::ReceiptMissing,
            Reason::ReceiptAmbiguous,
            Reason::EmbeddingSetMissing,
            Reason::EmbeddingSetNotOwn,
            Reason::EmbeddingSetAmbiguous,
            Reason::EmbeddingSetUnreadable,
            Reason::AboveMaxComments,
            Reason::EmbeddingDigestMismatch,
            Reason::ManifestUnprovable,
            Reason::ReceiptMismatch,
        ];
        let words: BTreeSet<&str> = all.iter().map(|r| r.as_str()).collect();
        assert_eq!(words.len(), all.len());
    }
}
