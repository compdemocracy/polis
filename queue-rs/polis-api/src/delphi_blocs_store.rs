//! Published numbers and their captured inputs, through the result reader.
//! No queue claims, live calculation, function over the job's input, or
//! participation connection is used.
use super::{MAX_DOCUMENTS, MAX_STORED_BYTES, Stored};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const FAMILY: &str = "Delphi_Blocs";
const MAX_FAMILY_BYTES: i64 = 2 * 1024 * 1024;

pub(super) enum Read {
    Stored(Stored),
    TooLarge,
    Unreadable,
}

/// A `json` value (`json` keeps a number as it was written) that serde
/// reads as a `u64`: a JSON number written as digits only, at most
/// `u64::MAX`. A string, a fraction, an exponent or a sign is not one.
/// Never an error: the cast is reached only by digits.
macro_rules! u64_sql {
    ($v:literal) => {
        concat!(
            "(CASE WHEN json_typeof(",
            $v,
            ")='number' AND (",
            $v,
            ")::text ~ '^[0-9]{1,20}$' THEN (",
            $v,
            ")::text::numeric<=18446744073709551615 ELSE false END)"
        )
    };
}

/// The capture row's read time when the row is the contract's
/// ([`super::decode_capture`]): an object of only its seven fields, none
/// twice; `schema`, `sha256` (64 lowercase hex), `read_at_ms`, `math` (only
/// `env`, 1 to 999 characters, and `tick`), `source_job_id` (1 to 64 bytes)
/// there; `freshness` absent, null or only its two counts; `source_created_at`
/// absent, null or at most 48 bytes; every number a `u64`. Otherwise null.
/// Over `v.j` (the row as `jsonb`) and `v.w` (the same text as `json`,
/// which keeps duplicate keys and numbers as written). The contract's own
/// decoder is the reference: `the_capture_rule_is_the_contracts` runs both.
macro_rules! capture_time_sql {
    () => {
        concat!(
            "CASE WHEN jsonb_typeof(v.j) IS DISTINCT FROM 'object' THEN NULL
      WHEN (SELECT count(*) FROM json_object_keys(v.w))
           <>(SELECT count(*) FROM jsonb_object_keys(v.j)) THEN NULL
      WHEN jsonb_typeof(v.j->'math') IS DISTINCT FROM 'object' THEN NULL
      WHEN (SELECT count(*) FROM json_object_keys(v.w->'math'))
           <>(SELECT count(*) FROM jsonb_object_keys(v.j->'math')) THEN NULL
      WHEN coalesce(jsonb_typeof(v.j->'freshness'),'null') NOT IN ('null','object') THEN NULL
      WHEN CASE WHEN jsonb_typeof(v.j->'freshness')='object'
                THEN (SELECT count(*) FROM json_object_keys(v.w->'freshness'))
                     <>(SELECT count(*) FROM jsonb_object_keys(v.j->'freshness'))
                ELSE false END THEN NULL
      WHEN (v.j - '{schema,sha256,read_at_ms,freshness,math,source_job_id,source_created_at}'::text[]='{}'::jsonb
            AND v.j->'schema'='\"polis-blocs.metadata/1\"'::jsonb
            AND jsonb_typeof(v.j->'sha256')='string' AND v.j->>'sha256' ~ '^[0-9a-f]{64}$'
            AND ",
            u64_sql!("v.w->'read_at_ms'"),
            "
            AND (v.j->'math') - '{env,tick}'::text[]='{}'::jsonb
            AND jsonb_typeof(v.j->'math'->'env')='string'
            AND char_length(v.j->'math'->>'env') BETWEEN 1 AND 999
            AND ",
            u64_sql!("v.w->'math'->'tick'"),
            "
            AND CASE WHEN jsonb_typeof(v.j->'freshness')='object'
                     THEN (v.j->'freshness') - '{vote_count,comment_count}'::text[]='{}'::jsonb
                          AND ",
            u64_sql!("v.w->'freshness'->'vote_count'"),
            " AND ",
            u64_sql!("v.w->'freshness'->'comment_count'"),
            "
                     ELSE true END
            AND jsonb_typeof(v.j->'source_job_id')='string'
            AND octet_length(v.j->>'source_job_id') BETWEEN 1 AND 64
            AND CASE jsonb_typeof(v.j->'source_created_at')
                     WHEN 'string' THEN octet_length(v.j->>'source_created_at')<=48
                     WHEN 'null' THEN true
                     ELSE v.j->'source_created_at' IS NULL END) IS NOT TRUE THEN NULL
      ELSE (v.w->>'read_at_ms')::numeric END"
        )
    };
}

/// Select by capture time, not completion time, in one order for every
/// stored form: a requested digest first, then the newest capture, then the
/// lowest job id. A requested digest takes one of the bounded document places
/// even when it predates the recent list. The capture facts are the family's
/// own `capture` row, written by the job that published it: no function reads
/// the job's input at request time. A result stored before that row existed
/// has none; its capture time is its document's (`source.capture_ms`), so it
/// is ranked among the others by that time and served with its freshness
/// unknown. Materialized size limits keep oversized values off the connection
/// and out of JSON decoding. The final sum bounds all transferred bodies.
///
/// The choice reads each family's small rows (`keys`): its digest and its
/// capture facts. A row whose last 25 bytes are `,"part":{"S":"document"}}`
/// is a document row (in a JSON object that ends so, the last `part` key is
/// the document's, and the last of duplicate keys is the one that counts), so
/// it is skipped there and its text is not parsed. The bytes are compared
/// because counting the characters of a long row costs time. Only an older
/// result (no capture row) has its document parsed to rank it. Only the
/// chosen families are parsed whole (`lines`), each row once: `OFFSET 0`
/// keeps the planner from copying the parse into every reference to the row.
///
/// One rule decides which stored results the choice may use: `usable`, in
/// `ranked`, the only place it is written. A result is usable when
/// everything the choice reads of it is well formed: every small row reads
/// as JSON; it has exactly one digest row, whose body is 64 lowercase hex;
/// and its capture time is readable. A result with a capture row (at most
/// one) takes its time from that row alone, and only when the row is the
/// contract's (`capture_time_sql`); a damaged row never falls back to the
/// document. A result with none (the older form) takes it from a document
/// that parses, and only when `source.capture_ms` is a `u64`. Nothing is
/// parsed that has not been checked first, so no stored result can fail the
/// statement while the choice is made.
///
/// Every path uses it (`picked`, `verdict`): the default choice and the
/// list of versions are made from usable results only, so an unusable one
/// never fails the answer for the others. Asked for by its digest, a usable
/// result is served; when no usable result has that digest, a readable
/// digest row that names it answers unreadable, and otherwise none is found.
/// A conversation whose stored results are all unusable is unreadable, never
/// "nothing stored". A family too large to read is outside the rule: it keeps
/// its place, last, and answers too large when it is among those read.
const SELECT: &str = concat!(
    r#"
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
), bounded AS MATERIALIZED (
 SELECT w.slot, w.job_id, w.source, w.atom_sha, octet_length(w.family)>$4::bigint AS too_large,
        CASE WHEN octet_length(w.family)<=$4::bigint THEN w.family END AS safe_family
 FROM (SELECT p.*, row_number() OVER () AS slot,
              public.pd_result_artifact_wire($1,p.artifact_id,$3)->>'wire' AS family
       FROM published p OFFSET 0) w
 WHERE w.family IS NOT NULL
), keys AS MATERIALIZED (
 SELECT b.slot, b.job_id, b.too_large, coalesce(x.whole,true) AS whole,
        CASE WHEN x.digests=1 THEN x.sha END AS sha, coalesce(x.captures,0) AS captures,
        CASE WHEN octet_length(x.cap)<=8192 THEN x.cap END AS capture
 FROM bounded b
 LEFT JOIN LATERAL (
   SELECT max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='sha256'
            AND jsonb_typeof(r->'body'->'S')='string' AND r->'body'->>'S' ~ '^[0-9a-f]{64}$') AS sha,
          count(*) FILTER (WHERE r->'part'->>'S'='sha256') AS digests,
          max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='capture') AS cap,
          count(*) FILTER (WHERE r->'part'->>'S'='capture') AS captures,
          bool_and(r IS NOT NULL) AS whole
   FROM (SELECT CASE WHEN pg_input_is_valid(line,'jsonb') THEN line::jsonb END AS r
         FROM unnest(string_to_array(b.safe_family,E'\n'))
         WITH ORDINALITY AS lines(line,n)
         WHERE n>1 AND line<>''
           AND substring(convert_to(line,'UTF8') FROM octet_length(line)-24)
               <>convert_to(',"part":{"S":"document"}}','UTF8') OFFSET 0) rows
 ) x ON true
), ranked AS MATERIALIZED (
 SELECT k.slot, k.job_id, k.sha, k.too_large, t.captured,
        k.whole AND k.sha IS NOT NULL AND t.captured IS NOT NULL AS usable
 FROM keys k
 LEFT JOIN LATERAL (
   SELECT "#,
    capture_time_sql!(),
    r#" AS captured
   FROM (SELECT CASE WHEN pg_input_is_valid(k.capture,'jsonb') THEN k.capture::jsonb END AS j,
                CASE WHEN pg_input_is_valid(k.capture,'jsonb') THEN k.capture::json END AS w
         WHERE k.captures=1 OFFSET 0) v
   UNION ALL
   SELECT CASE WHEN pg_input_is_valid(s.doc,'jsonb') THEN (
            SELECT CASE WHEN "#,
    u64_sql!("q.v"),
    r#" THEN q.v::text::numeric END
            FROM (SELECT s.doc::json#>'{source,capture_ms}' AS v OFFSET 0) q) END
   FROM (SELECT max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='document') AS doc
         FROM (SELECT CASE WHEN pg_input_is_valid(line,'jsonb') THEN line::jsonb END AS r
               FROM bounded b CROSS JOIN LATERAL unnest(string_to_array(b.safe_family,E'\n'))
                    WITH ORDINALITY AS lines(line,n)
               WHERE k.captures=0 AND k.whole AND k.sha IS NOT NULL AND b.slot=k.slot
                 AND n>1 AND line<>'' OFFSET 0) rows
         OFFSET 0) s
   WHERE k.captures=0
 ) t ON true
), picked AS MATERIALIZED (
 SELECT r.slot, row_number() OVER (
          ORDER BY (r.sha=$5) DESC NULLS LAST, r.captured DESC NULLS LAST, r.job_id) AS place
 FROM ranked r
 WHERE (r.usable OR r.too_large)
   AND ($5::text IS NULL OR EXISTS (SELECT FROM ranked x WHERE x.usable AND x.sha=$5))
 ORDER BY place
 LIMIT $6
), verdict AS MATERIALIZED (
 SELECT CASE WHEN EXISTS (SELECT FROM picked) THEN 'served'
             WHEN EXISTS (SELECT FROM ranked r WHERE $5::text IS NULL OR r.sha=$5) THEN 'unusable'
             ELSE 'none' END AS verdict
), lines AS MATERIALIZED (
 SELECT k.place,b.job_id,b.source,b.atom_sha,b.too_large,x.doc,x.sha,x.cap,x.ours,x.documents,x.digests,x.captures
 FROM bounded b
 CROSS JOIN LATERAL (SELECT p.place FROM picked p WHERE p.slot=b.slot OFFSET 0) k
 LEFT JOIN LATERAL (
   SELECT max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='document') AS doc,
          max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='sha256') AS sha,
          max(r->'body'->>'S') FILTER (WHERE r->'part'->>'S'='capture') AS cap,
          bool_and(coalesce(r->'job_id'->>'S'=b.job_id AND r->'conversation_id'->>'S'=$2::text,false)) AS ours,
          count(*) FILTER (WHERE r->'part'->>'S'='document') AS documents,
          count(*) FILTER (WHERE r->'part'->>'S'='sha256') AS digests,
          count(*) FILTER (WHERE r->'part'->>'S'='capture') AS captures
   FROM (SELECT line::jsonb AS r FROM unnest(string_to_array(b.safe_family,E'\n'))
         WITH ORDINALITY AS lines(line,n) WHERE n>1 AND line<>'' OFFSET 0) rows
 ) x ON true
), chosen AS MATERIALIZED (
 SELECT l.*, l.too_large OR coalesce(octet_length(l.cap)>8192,false) AS oversized,
        CASE WHEN octet_length(l.cap)<=8192 THEN l.cap END AS capture
 FROM lines l
), budget AS MATERIALIZED (
 SELECT coalesce(bool_or(oversized),false)
     OR coalesce(sum(coalesce(octet_length(doc),0)+coalesce(octet_length(capture),0)+64),0)>$7::bigint AS exceeded FROM chosen
)
SELECT budget.exceeded, c.job_id,
       CASE WHEN octet_length(c.source)<=36 THEN c.source END,
       CASE WHEN octet_length(c.atom_sha)=64 THEN c.atom_sha END,
       CASE WHEN octet_length(c.sha)=64 THEN c.sha END,
       c.ours AND c.documents=1 AND c.digests=1
         AND (c.captures=0 OR (c.captures=1 AND c.cap IS NOT NULL)) AS bound,
       CASE WHEN NOT budget.exceeded THEN convert_to(c.doc,'UTF8') END,
       CASE WHEN NOT budget.exceeded THEN convert_to(c.capture,'UTF8') END,
       verdict.verdict
FROM verdict CROSS JOIN budget LEFT JOIN chosen c ON true
ORDER BY c.place
"#
);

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
    let mut seen: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    for row in rows {
        // No row was chosen: the one row says whether results are stored
        // that the rule leaves out (unreadable) or none is (nothing stored,
        // or no stored result has the digest asked for).
        match row.try_get::<_, &str>(8)? {
            "served" => {}
            "unusable" => return Ok(Read::Unreadable),
            _ => return Ok(Read::Stored(stored)),
        }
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
        let capture: Option<Vec<u8>> = row.try_get(7)?;
        anyhow::ensure!(
            sha == format!("{:x}", Sha256::digest(&document)),
            "report stored digest"
        );
        if document.len() > 1024 * 1024 {
            return Ok(Read::TooLarge);
        }
        let report =
            super::document::decode(&document).map_err(|_| anyhow::anyhow!("blocs document"))?;
        // The document is bound to the job that published it with or without
        // a capture row: its run and input digest are the job's own.
        anyhow::ensure!(
            report.source.run == source && report.source.input_sha256 == atom_sha,
            "blocs document binding"
        );
        if let Some(bytes) = &capture {
            let facts =
                super::decode_capture(bytes).map_err(|_| anyhow::anyhow!("blocs capture"))?;
            anyhow::ensure!(
                facts.sha256 == atom_sha
                    && facts.source_job_id == source
                    && facts.read_at_ms == report.source.capture_ms
                    && facts.math.tick == report.source.math_tick
                    && facts.freshness.as_ref().is_none_or(|f| {
                        u64::try_from(report.counts.submitted_statements)
                            .is_ok_and(|submitted| f.comment_count == submitted)
                    }),
                "blocs capture binding"
            );
        }
        if let Some(previous) = seen.insert(sha.clone(), capture.clone()) {
            anyhow::ensure!(previous == capture, "report conflicting capture");
        } else {
            if let Some(bytes) = capture {
                stored.captures.insert(sha, bytes);
            }
            stored.documents.push(document);
        }
    }
    Ok(Read::Stored(stored))
}

#[cfg(all(test, feature = "db-tests"))]
#[path = "delphi_blocs_store_tests.rs"]
mod tests;
