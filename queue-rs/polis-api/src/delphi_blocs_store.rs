//! Published numbers and their captured inputs, through the result reader.
//! No queue claims, live calculation, or participation connection is used.
use super::{MAX_DOCUMENTS, MAX_STORED_BYTES, Stored};
use sha2::{Digest, Sha256};

const FAMILY: &str = "Delphi_Blocs";
const MAX_FAMILY_BYTES: i64 = 2 * 1024 * 1024;

pub(super) enum Read {
    Stored(Stored),
    TooLarge,
    Unreadable,
}

/// Select by capture time, not completion time. A requested digest takes one
/// of the bounded document places even when it predates the recent list.
/// Materialized size gates keep oversized wire/atom values off the connection
/// and out of JSON decoding. The final sum bounds all transferred bodies.
const SELECT: &str = r#"
WITH published AS MATERIALIZED (
 SELECT p.artifact_id, j.job_id, j.job_config#>>'{derived,source,job_id}' AS source,
        j.job_config#>>'{derived,atom,sha256}' AS atom_sha
 FROM public.delphi_result_publications p
 JOIN public.delphi_result_jobs j ON j.env=p.env AND j.job_id=p.job_id
 WHERE p.env=$1 AND p.zid=$2 AND j.conversation_id=$2::text
   AND j.status='COMPLETED' AND j.job_type='derived'
   AND j.job_config#>>'{derived,operation}'='blocs_numbers'
   AND j.job_config#>>'{derived,version}'='1'
   AND j.job_config#>>'{derived,env}'=$1
   AND j.job_config#>>'{derived,source,conversation_id}'=$2::text
   AND p.scope_key='derived:' || (j.job_config#>>'{derived,key}')
), wire AS MATERIALIZED (
 SELECT p.*, public.pd_result_artifact_wire($1,p.artifact_id,$3)->>'wire' AS family,
        (public.pd_blocs_metadata($1,p.job_id::uuid) || jsonb_build_object('source_created_at',left(public.pd_run_record($1,p.source::uuid)->>'created_at',48)))::text AS atom
 FROM published p
), bounded AS MATERIALIZED (
 SELECT *, octet_length(family)>$4::bigint OR octet_length(atom)>4096 AS too_large,
        CASE WHEN octet_length(family)<=$4::bigint THEN family END AS safe_family,
        CASE WHEN octet_length(atom)<=4096 THEN atom END AS safe_atom
 FROM wire WHERE family IS NOT NULL
), parts AS MATERIALIZED (
 SELECT b.job_id,b.source,b.atom_sha,b.too_large,b.safe_atom AS atom,
        b.safe_atom::jsonb#>>'{read_at_ms}' AS captured,
        x.doc,x.sha,x.ours,x.documents,x.digests
 FROM bounded b
 LEFT JOIN LATERAL (
   SELECT max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='document') AS doc,
          max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='sha256') AS sha,
          bool_and(coalesce(r->'job_id'->>'S'=b.job_id AND r->'conversation_id'->>'S'=$2::text,false)) AS ours,
          count(*) FILTER (WHERE r->'part'->>'S'='document') AS documents,
          count(*) FILTER (WHERE r->'part'->>'S'='sha256') AS digests
   FROM (SELECT line::jsonb AS r FROM unnest(string_to_array(b.safe_family,E'\n'))
         WITH ORDINALITY AS lines(line,n) WHERE n>1 AND line<>'') rows
 ) x ON true
), chosen AS MATERIALIZED (
 SELECT * FROM parts
 ORDER BY (sha=$5) DESC NULLS LAST, captured::numeric DESC NULLS LAST, job_id
 LIMIT $6
), budget AS (
 SELECT coalesce(bool_or(too_large),false)
     OR coalesce(sum(coalesce(octet_length(doc),0)+coalesce(octet_length(atom),0)+64),0)>$7::bigint AS exceeded FROM chosen
)
SELECT budget.exceeded, c.job_id,
       CASE WHEN octet_length(c.source)<=36 THEN c.source END,
       CASE WHEN octet_length(c.atom_sha)=64 THEN c.atom_sha END,
       CASE WHEN octet_length(c.sha)=64 THEN c.sha END,
       c.ours AND c.documents=1 AND c.digests=1 AS bound,
       CASE WHEN NOT budget.exceeded THEN convert_to(c.doc,'UTF8') END,
       CASE WHEN NOT budget.exceeded THEN convert_to(c.atom,'UTF8') END
FROM chosen c CROSS JOIN budget
"#;

pub(super) fn read(
    c: &mut postgres::Client,
    env: &str,
    zid: i32,
    version: Option<&str>,
) -> anyhow::Result<Read> {
    let rows = c.query(
        SELECT,
        &[
            &env,
            &zid,
            &FAMILY,
            &MAX_FAMILY_BYTES,
            &version,
            &(MAX_DOCUMENTS as i64),
            &(MAX_STORED_BYTES as i64),
        ],
    )?;
    // Keep transport/database failures typed for the route's busy handling;
    // a successfully read row with invalid content is instead unreadable.
    Ok(decode(rows).unwrap_or(Read::Unreadable))
}

fn decode(rows: Vec<postgres::Row>) -> anyhow::Result<Read> {
    let mut stored = Stored::default();
    for row in rows {
        if row.try_get::<_, bool>(0)? {
            return Ok(Read::TooLarge);
        }
        anyhow::ensure!(
            row.try_get::<_, Option<bool>>(5)? == Some(true),
            "report result binding"
        );
        let source: String = row.try_get(2)?;
        let atom_sha: String = row.try_get(3)?;
        let sha: String = row.try_get(4)?;
        let document: Vec<u8> = row.try_get(6)?;
        let atom: Vec<u8> = row.try_get(7)?;
        anyhow::ensure!(
            sha == format!("{:x}", Sha256::digest(&document)),
            "report stored digest"
        );
        if document.len() > 1024 * 1024 {
            return Ok(Read::TooLarge);
        }
        let report =
            super::document::decode(&document).map_err(|_| anyhow::anyhow!("blocs document"))?;
        let capture: serde_json::Value = serde_json::from_slice(&atom)?;
        anyhow::ensure!(
            capture["schema"] == "polis-blocs.metadata/1"
                && capture["sha256"] == atom_sha
                && capture["source_job_id"] == source
                && report.source.run == source
                && report.source.input_sha256 == atom_sha
                && capture["read_at_ms"].as_u64() == Some(report.source.capture_ms)
                && capture["math"]["tick"].as_u64() == Some(report.source.math_tick),
            "blocs capture binding"
        );
        if let Some(previous) = stored.captures.insert(sha, atom.clone()) {
            anyhow::ensure!(previous == atom, "report conflicting capture");
        } else {
            stored.documents.push(document);
        }
    }
    Ok(Read::Stored(stored))
}

#[cfg(all(test, feature = "db-tests"))]
#[path = "delphi_blocs_store_tests.rs"]
mod tests;
