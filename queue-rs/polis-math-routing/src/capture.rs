//! Routing's own capture: one read-only statement over one `math_main` row,
//! giving the update's tick, T (`last_vote_timestamp`), `modified`, and the
//! seven keys of the Python engine's document that the routing plan reads
//! (`polis-routing-plan`, `Projection::parse`), each taken by name from the
//! document read once as `json`, so the read is the same on a `json` or a
//! `jsonb` column:
//! `group-votes`, `pca` holding only `comment-extremity`, `tids`,
//! `meta-tids`, `comment-priorities`, `group-clusters`, and
//! `base-clusters` holding only `id` and `members`.
//!
//! Each `base-clusters.members` list is replaced, in the statement, by a
//! list of zeros of the same length: the plan crate's membership check reads
//! only how many participants each base cluster holds. No participant id
//! leaves the database, and none is stored. The document's other fields
//! (`in-conv`, `user-vote-counts`, `votes-base`, `repness`, ...) are not
//! read.
//!
//! The size limit is checked in the statement over exactly these keys: past
//! it only the length and the row's tick leave the database. A row whose
//! `math_tick` is negative (the column's default, before any math committed)
//! is refused, and its document is not sent.
//!
//! A routing job's stored input is the capture's canonical byte form
//! (`canonical_bytes`), named by its SHA-256; `from_stored` reads those bytes
//! back, so the admission's decode and the run's decode read the same bytes.
use anyhow::{Result, anyhow, ensure};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::sha256_hex;
use postgres::Client;
use serde_json::{Map, Value, json};
use std::fmt;

/// The version of a routing capture's canonical byte form and of its
/// source id.
pub const ROUTING_CAPTURE_SCHEMA: &str = "polis-math.routing-capture/1";

/// The default limit on a routing capture's size, in bytes of its JSON text.
pub const DEFAULT_MAX_CAPTURE_BYTES: i32 = 4 * 1024 * 1024;

/// The keys of the routing capture, as the plan crate reads them.
pub const ROUTING_KEYS: [&str; 7] = [
    "group-votes",
    "pca",
    "tids",
    "meta-tids",
    "comment-priorities",
    "group-clusters",
    "base-clusters",
];

/// The one statement. `$1` the conversation, `$2` the math label, `$3` the
/// size limit in bytes. The projection is built once, in the lateral
/// subquery; the outer select sends it only when the tick is committed and
/// the projection fits. A `base-clusters` that is not an object, a
/// `members` that is not a list, or a member entry that is not a list is
/// passed on as stored, for the plan crate to refuse.
///
/// The document is read once: `json_to_record` takes it as its one argument,
/// so it is fetched, decompressed and parsed one time. (Each
/// `m.data -> 'key'` on a `json` column would fetch and parse the whole
/// document again.) `OFFSET 0` keeps the planner from writing the projection
/// into the outer select, where it would be built once for each of the three
/// places that name it.
pub const ROUTING_CAPTURE_SQL: &str = "\
SELECT m.math_tick, m.last_vote_timestamp, m.modified, \
       octet_length(p.doc)::bigint AS doc_bytes, \
       CASE WHEN m.math_tick >= 0 AND octet_length(p.doc) <= $3::integer \
            THEN p.doc END AS doc \
FROM public.math_main m \
CROSS JOIN LATERAL (SELECT json_build_object( \
    'group-votes', d.\"group-votes\", \
    'pca', json_build_object( \
        'comment-extremity', d.\"pca\" -> 'comment-extremity'), \
    'tids', d.\"tids\", \
    'meta-tids', d.\"meta-tids\", \
    'comment-priorities', d.\"comment-priorities\", \
    'group-clusters', d.\"group-clusters\", \
    'base-clusters', CASE WHEN json_typeof(d.\"base-clusters\") = 'object' THEN json_build_object( \
        'id', d.\"base-clusters\" -> 'id', \
        'members', CASE WHEN json_typeof(d.\"base-clusters\" -> 'members') = 'array' THEN ( \
            SELECT coalesce(json_agg(CASE WHEN json_typeof(e.v) = 'array' \
                THEN array_to_json(array_fill(0, ARRAY[json_array_length(e.v)])) \
                ELSE e.v END ORDER BY e.o), '[]'::json) \
            FROM json_array_elements(d.\"base-clusters\" -> 'members') WITH ORDINALITY AS e(v, o)) \
          ELSE d.\"base-clusters\" -> 'members' END) \
      ELSE d.\"base-clusters\" END \
  )::text AS doc \
  FROM json_to_record(m.data::json) AS d( \
    \"group-votes\" json, \"pca\" json, \"tids\" json, \"meta-tids\" json, \
    \"comment-priorities\" json, \"group-clusters\" json, \"base-clusters\" json) \
  OFFSET 0) p \
WHERE m.zid = $1::integer AND m.math_env = $2::text";

/// Why a routing capture is refused.
#[derive(Debug)]
pub enum CaptureError {
    /// No `math_main` row for this conversation and label.
    Absent,
    /// The row's `math_tick` is negative: no math has committed.
    Uncommitted {
        math_tick: i64,
    },
    /// The projection is larger than the limit; only its length and the
    /// row's tick were read.
    TooLarge {
        bytes: i64,
        limit: i32,
        math_tick: i64,
    },
    /// The projection is not the shape the statement builds (the part's
    /// name), on the row of this tick.
    Shape {
        field: &'static str,
        math_tick: i64,
    },
    Database(postgres::Error),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => write!(f, "routing_capture_absent"),
            Self::Uncommitted { math_tick } => {
                write!(f, "routing_capture_uncommitted: math_tick {math_tick}")
            }
            Self::TooLarge {
                bytes,
                limit,
                math_tick,
            } => write!(
                f,
                "routing_capture_too_large: {bytes} bytes, limit {limit}, math_tick {math_tick}"
            ),
            Self::Shape { field, math_tick } => {
                write!(f, "routing_capture_shape: {field}, math_tick {math_tick}")
            }
            Self::Database(e) => write!(
                f,
                "routing_capture_database: {}",
                polis_queue_adapter::math::named(e)
            ),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<postgres::Error> for CaptureError {
    fn from(e: postgres::Error) -> Self {
        Self::Database(e)
    }
}

/// One update of one conversation's math, as the routing plan reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutingCapture {
    zid: i32,
    math_env: String,
    math_tick: i64,
    last_vote_timestamp: i64,
    modified: Option<i64>,
    /// The seven keys, as read.
    projection: Map<String, Value>,
}

impl RoutingCapture {
    /// Reads the capture of (`zid`, `math_env`) in one statement, in a
    /// read-only transaction of its own on `client` (the read pool's capture
    /// session, whose statement and lock timeouts bound it).
    pub fn read(
        client: &mut Client,
        zid: i32,
        math_env: &str,
        max_bytes: i32,
    ) -> Result<Self, CaptureError> {
        let mut tx = client.build_transaction().read_only(true).start()?;
        let row = tx.query_opt(ROUTING_CAPTURE_SQL, &[&zid, &math_env, &max_bytes])?;
        tx.commit()?;
        let Some(row) = row else {
            return Err(CaptureError::Absent);
        };
        let math_tick: i64 = row.try_get("math_tick")?;
        let last_vote_timestamp: i64 = row.try_get("last_vote_timestamp")?;
        let modified: Option<i64> = row.try_get("modified")?;
        let doc_bytes: i64 = row.try_get("doc_bytes")?;
        let doc: Option<String> = row.try_get("doc")?;
        if math_tick < 0 {
            return Err(CaptureError::Uncommitted { math_tick });
        }
        let Some(doc) = doc else {
            return Err(CaptureError::TooLarge {
                bytes: doc_bytes,
                limit: max_bytes,
                math_tick,
            });
        };
        Self::from_row(
            zid,
            math_env,
            math_tick,
            last_vote_timestamp,
            modified,
            &doc,
        )
    }

    /// The capture from one row's columns and its projection's JSON text, as
    /// the statement returns them: an object of exactly the seven keys.
    pub fn from_row(
        zid: i32,
        math_env: &str,
        math_tick: i64,
        last_vote_timestamp: i64,
        modified: Option<i64>,
        projection: &str,
    ) -> Result<Self, CaptureError> {
        if math_tick < 0 {
            return Err(CaptureError::Uncommitted { math_tick });
        }
        let shape = |field| CaptureError::Shape { field, math_tick };
        let Ok(Value::Object(projection)) = serde_json::from_str::<Value>(projection) else {
            return Err(shape("projection"));
        };
        if !is_routing_projection(&projection) {
            return Err(shape("projection"));
        }
        Ok(Self {
            zid,
            math_env: math_env.to_owned(),
            math_tick,
            last_vote_timestamp,
            modified,
            projection,
        })
    }

    /// The capture a routing job stored: its canonical bytes, read back. Any
    /// other bytes (another schema, a key more or less, a form that is not
    /// canonical) are refused.
    pub fn from_stored(bytes: &[u8]) -> Result<Self> {
        let Ok(Value::Object(mut doc)) = serde_json::from_slice::<Value>(bytes) else {
            return Err(anyhow!("routing_capture_stored: not an object"));
        };
        ensure!(
            doc.get("schema").and_then(Value::as_str) == Some(ROUTING_CAPTURE_SCHEMA),
            "routing_capture_stored: schema"
        );
        let int = |doc: &Map<String, Value>, k: &str| {
            doc.get(k)
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("routing_capture_stored: {k}"))
        };
        let zid = i32::try_from(int(&doc, "zid")?)?;
        let math_tick = int(&doc, "math_tick")?;
        let last_vote_timestamp = int(&doc, "last_vote_timestamp")?;
        let modified = match doc.get("modified") {
            Some(Value::Null) => None,
            _ => Some(int(&doc, "modified")?),
        };
        let math_env = doc
            .get("math_env")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("routing_capture_stored: math_env"))?
            .to_owned();
        let Some(Value::Object(projection)) = doc.remove("projection") else {
            return Err(anyhow!("routing_capture_stored: projection"));
        };
        ensure!(
            doc.len() == 6 && is_routing_projection(&projection) && math_tick >= 0,
            "routing_capture_stored: shape"
        );
        let capture = Self {
            zid,
            math_env,
            math_tick,
            last_vote_timestamp,
            modified,
            projection,
        };
        ensure!(
            capture.canonical_bytes() == bytes,
            "routing_capture_stored: not canonical"
        );
        Ok(capture)
    }

    pub fn zid(&self) -> i32 {
        self.zid
    }

    pub fn math_env(&self) -> &str {
        &self.math_env
    }

    pub fn math_tick(&self) -> i64 {
        self.math_tick
    }

    /// T: the update's `last_vote_timestamp`, the moment its votes run up to.
    pub fn t(&self) -> i64 {
        self.last_vote_timestamp
    }

    pub fn modified(&self) -> Option<i64> {
        self.modified
    }

    /// One of the seven keys as read; `None` for any other name.
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.projection.get(name)
    }

    /// The seven keys as canonical JSON: what the plan crate parses.
    pub fn projection_bytes(&self) -> Vec<u8> {
        canonical_json(&Value::Object(self.projection.clone()))
    }

    /// The canonical byte form: the row's columns the plan reads and the
    /// seven keys. The stored input is these bytes.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        canonical_json(&json!({
            "schema": ROUTING_CAPTURE_SCHEMA,
            "zid": self.zid,
            "math_env": self.math_env,
            "math_tick": self.math_tick,
            "last_vote_timestamp": self.last_vote_timestamp,
            "modified": self.modified,
            "projection": Value::Object(self.projection.clone()),
        }))
    }

    /// SHA-256 of the canonical bytes: the stored input's key.
    pub fn digest(&self) -> String {
        sha256_hex(&self.canonical_bytes())
    }

    /// The source id naming the update: `tick:<math_tick>;capture:<digest>`.
    /// The digest covers the conversation, the label, T and the seven keys.
    pub fn source_id(&self) -> String {
        format!("tick:{};capture:{}", self.math_tick, self.digest())
    }
}

/// Exactly the seven keys, `pca` an object holding only
/// `comment-extremity`.
fn is_routing_projection(p: &Map<String, Value>) -> bool {
    p.len() == ROUTING_KEYS.len()
        && ROUTING_KEYS.iter().all(|k| p.contains_key(*k))
        && p.get("pca")
            .and_then(Value::as_object)
            .is_some_and(|pca| pca.len() == 1 && pca.contains_key("comment-extremity"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A projection as the statement builds it from a jsonb column.
    const PROJECTION: &str = r#"{"group-votes" : {"0" : {"n-members" : 3, "votes" : {"3" : {"A" : 1, "D" : 0, "S" : 2}}}}, "pca" : {"comment-extremity" : [0.5, 0.0, 1.25]}, "tids" : [3, 7, 1], "meta-tids" : null, "comment-priorities" : {"3": 1.5}, "group-clusters" : [{"id": 0, "members": [0], "center": [0.5, -0.5]}], "base-clusters" : {"id" : [0], "members" : [[0, 0, 0]]}}"#;

    fn capture(projection: &str) -> RoutingCapture {
        match RoutingCapture::from_row(
            12,
            "prod",
            41,
            1_700_000_000_123,
            Some(1_700_000_000_456),
            projection,
        ) {
            Ok(c) => c,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn routing_capture_byte_form_is_pinned_and_reads_back() {
        let a = capture(PROJECTION);
        let text = String::from_utf8(a.canonical_bytes()).unwrap_or_default();
        // Pinned: a change to the byte form is a change to every stored key.
        assert_eq!(
            text,
            r#"{"last_vote_timestamp":1700000000123,"math_env":"prod","math_tick":41,"modified":1700000000456,"projection":{"base-clusters":{"id":[0],"members":[[0,0,0]]},"comment-priorities":{"3":1.5},"group-clusters":[{"center":[0.5,-0.5],"id":0,"members":[0]}],"group-votes":{"0":{"n-members":3,"votes":{"3":{"A":1,"D":0,"S":2}}}},"meta-tids":null,"pca":{"comment-extremity":[0.5,0.0,1.25]},"tids":[3,7,1]},"schema":"polis-math.routing-capture/1","zid":12}"#
        );
        assert_eq!(a.digest(), sha256_hex(text.as_bytes()));
        assert_eq!(a.source_id(), format!("tick:41;capture:{}", a.digest()));
        // The stored bytes read back to the same capture, and only they do.
        let back = RoutingCapture::from_stored(&a.canonical_bytes());
        assert!(back.is_ok_and(|b| b == a));
        let spaced = text.replace(',', ", ");
        assert!(RoutingCapture::from_stored(spaced.as_bytes()).is_err());
        let other = text.replace("routing-capture/1", "routing-capture/2");
        assert!(RoutingCapture::from_stored(other.as_bytes()).is_err());
        let mut v: Value = serde_json::from_slice(&a.canonical_bytes()).unwrap_or(Value::Null);
        v["modified"] = Value::Null;
        let null_modified = canonical_json(&v);
        assert!(RoutingCapture::from_stored(&null_modified).is_ok_and(|c| c.modified().is_none()));
    }

    #[test]
    fn a_routing_capture_holds_the_seven_keys_and_nothing_else() {
        let a = capture(PROJECTION);
        let text = String::from_utf8(a.projection_bytes()).unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let keys: Vec<&str> = v
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let mut want = ROUTING_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys, want);
        // A participant field, or a pca part the plan does not read, is refused.
        let more = PROJECTION.replacen('{', r#"{"in-conv" : [11, 12], "#, 1);
        assert!(matches!(
            RoutingCapture::from_row(1, "prod", 3, 0, None, &more),
            Err(CaptureError::Shape {
                field: "projection",
                math_tick: 3
            })
        ));
        let comps = PROJECTION.replace(r#""pca" : {"#, r#""pca" : {"comps" : [], "#);
        assert!(matches!(
            RoutingCapture::from_row(1, "prod", 3, 0, None, &comps),
            Err(CaptureError::Shape { .. })
        ));
        assert!(matches!(
            RoutingCapture::from_row(1, "prod", -1, 0, None, PROJECTION),
            Err(CaptureError::Uncommitted { math_tick: -1 })
        ));
    }

    #[test]
    fn the_statement_names_every_key_and_no_participant_field() {
        for key in ROUTING_KEYS {
            assert!(ROUTING_CAPTURE_SQL.contains(&format!("'{key}'")), "{key}");
        }
        for absent in [
            "in-conv",
            "user-vote-counts",
            "votes-base",
            "repness",
            "'comps'",
            "'center'",
        ] {
            assert!(!ROUTING_CAPTURE_SQL.contains(absent), "{absent}");
        }
    }
}
