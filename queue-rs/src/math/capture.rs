//! The capture: one read-only statement over one `math_main` row, giving the
//! update's tick, the moment its votes run up to (T, `last_vote_timestamp`),
//! `caching_tick`, `modified`, and the fields of the Python engine's document
//! (`math_main.data`) that the math steps read or compare with, each named.
//! The document's other fields are not read (`LEFT_OUT` names the large ones
//! an earlier form of the capture copied).
//!
//! The document is read once, as `json`, and every value is taken by name, so
//! the read is the same on a `json` or a `jsonb` column. The projection's size is
//! checked in the statement: past the limit only its length leaves the
//! database. A row whose `math_tick` is negative (the column's default, before
//! any math committed) is refused, and its document is not sent.
use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use polis_pca_kmeans::{Pid, Tid};
use postgres::{Client, GenericClient, IsolationLevel, Row};
use serde_json::{Map, Value, json};

use super::canonical::canonical_json;
use super::sha256_hex;

/// The version of the capture's canonical byte form and of its source id.
/// `/2` leaves out the fields in `LEFT_OUT`, which `/1` copied; a capture of
/// one form is never read as the other (`from_row` refuses a projection
/// with a field more or less, and the schema is in the digest).
pub const CAPTURE_SCHEMA: &str = "polis-math-capture/2";

/// The default limit on the projection's size, in bytes of its JSON text.
pub const DEFAULT_PROJECTION_LIMIT: i32 = 4 * 1024 * 1024;

/// The document fields the capture reads, by the names the Python engine
/// writes (`delphi/polismath/conversation/conversation.py`, `to_dict`).
/// `pca` is read as its two parts only (`center`, `comps`). `tids` is the
/// column order `pca.center` and `pca.comps` are aligned to.
///
/// Who reads each: the steps fold with `mod-out`; a chain's seed takes
/// `tids`, `in-conv`, `pca`, `base-clusters` and `group-clusters`; the
/// comparison with Python reads those and `meta-tids`, `repness` and
/// `consensus`.
pub const FIELDS: [&str; 9] = [
    "mod-out",
    "meta-tids",
    "in-conv",
    "tids",
    "pca",
    "base-clusters",
    "group-clusters",
    "repness",
    "consensus",
];

/// Fields of the document the capture does not copy, though `/1` did:
/// nothing that reads a capture reads them, and `votes-base` (a count of
/// agrees, disagrees and votes per comment per base cluster) grows as
/// comments times base clusters, so on the largest conversations it alone
/// passed the projection limit. A step that needs one reads it from its own
/// source.
pub const LEFT_OUT: [&str; 3] = ["user-vote-counts", "votes-base", "comment-priorities"];

/// The fields Python stores on the served axis (it writes them through
/// `emit_axis`, `delphi/polismath/conversation/conversation.py`,
/// `_apply_legacy_blob_shape`). The capture keeps them exactly as stored.
pub const SERVED_AXIS: [&str; 4] = [
    "pca.center",
    "base-clusters.x",
    "base-clusters.y",
    "group-clusters[].center",
];

/// The one statement. `$1` the conversation, `$2` the math label, `$3` the
/// projection limit in bytes.
///
/// The document is read once. `json_to_record` takes it as its one argument,
/// so it is fetched, decompressed and parsed one time, and gives the named
/// fields as they are written; the document's other fields are passed over.
/// (Each `m.data -> 'field'` on a `json` column would fetch and parse the
/// whole document again.) `OFFSET 0` keeps the planner from writing the
/// projection into the outer select, where it would be built once for each of
/// the three places that name it. The outer select sends the projection only
/// when the tick is committed and it fits.
pub const CAPTURE_SQL: &str = "\
SELECT m.math_tick, m.last_vote_timestamp, m.caching_tick, m.modified, \
       octet_length(p.doc)::bigint AS doc_bytes, \
       CASE WHEN m.math_tick >= 0 AND octet_length(p.doc) <= $3::integer \
            THEN p.doc END AS doc \
FROM public.math_main m \
CROSS JOIN LATERAL (SELECT json_build_object( \
    'mod-out', d.\"mod-out\", \
    'meta-tids', d.\"meta-tids\", \
    'in-conv', d.\"in-conv\", \
    'tids', d.\"tids\", \
    'pca', json_build_object( \
        'center', d.\"pca\" -> 'center', \
        'comps', d.\"pca\" -> 'comps'), \
    'base-clusters', d.\"base-clusters\", \
    'group-clusters', d.\"group-clusters\", \
    'repness', d.\"repness\", \
    'consensus', d.\"consensus\" \
  )::text AS doc \
  FROM json_to_record(m.data::json) AS d( \
    \"mod-out\" json, \"meta-tids\" json, \"in-conv\" json, \"tids\" json, \"pca\" json, \
    \"base-clusters\" json, \"group-clusters\" json, \"repness\" json, \"consensus\" json) \
  OFFSET 0) p \
WHERE m.zid = $1::integer AND m.math_env = $2::text";

/// The limits of one capture read.
#[derive(Clone, Copy, Debug)]
pub struct CaptureLimits {
    /// The largest projection accepted, in bytes of its JSON text.
    pub projection_bytes: i32,
    /// The statement timeout of the read's transaction.
    pub statement_timeout: Duration,
}

impl Default for CaptureLimits {
    fn default() -> Self {
        Self {
            projection_bytes: DEFAULT_PROJECTION_LIMIT,
            statement_timeout: Duration::from_secs(2),
        }
    }
}

/// Why a capture is refused.
#[derive(Debug)]
pub enum CaptureError {
    /// No `math_main` row for this conversation and label.
    Absent,
    /// The row's `math_tick` is negative: no math has committed.
    Uncommitted {
        math_tick: i64,
    },
    /// The projection is larger than the limit; only its length (and the
    /// row's tick, so a caller can record which update it refused) was read.
    TooLarge {
        bytes: i64,
        limit: i32,
        math_tick: i64,
    },
    /// A field is not the shape the capture reads (the field's name), with
    /// the row's `math_tick` when the row was read (so a caller records the
    /// update it refused); none for stored bytes that do not parse.
    Shape {
        field: &'static str,
        math_tick: Option<i64>,
    },
    Database(postgres::Error),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => write!(f, "math_capture_absent"),
            Self::Uncommitted { math_tick } => {
                write!(f, "math_capture_uncommitted: math_tick {math_tick}")
            }
            Self::TooLarge {
                bytes,
                limit,
                math_tick,
            } => {
                write!(
                    f,
                    "math_capture_too_large: {bytes} bytes, limit {limit}, math_tick {math_tick}"
                )
            }
            Self::Shape {
                field,
                math_tick: Some(t),
            } => write!(f, "math_capture_shape: {field}, math_tick {t}"),
            Self::Shape {
                field,
                math_tick: None,
            } => write!(f, "math_capture_shape: {field}"),
            Self::Database(e) => write!(f, "math_capture_database: {}", super::named(e)),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Stored bytes that are not a capture's canonical form.
const STORED: CaptureError = CaptureError::Shape {
    field: "stored",
    math_tick: None,
};

impl From<postgres::Error> for CaptureError {
    fn from(e: postgres::Error) -> Self {
        Self::Database(e)
    }
}

/// One update of one conversation's math, as the Python engine committed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Capture {
    zid: i32,
    math_env: String,
    math_tick: i64,
    last_vote_timestamp: i64,
    caching_tick: i64,
    modified: Option<i64>,
    moderated_out: BTreeSet<Tid>,
    meta_tids: BTreeSet<Tid>,
    in_conv: BTreeSet<Pid>,
    /// `in-conv` in the order the document holds it.
    in_conv_order: Vec<Pid>,
    /// The projection as read, every field of `FIELDS` present.
    projection: Map<String, Value>,
}

/// Reads the capture of (`zid`, `math_env`) in one statement, on a read-only
/// transaction of its own on `client`.
pub fn read_capture(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    limits: &CaptureLimits,
) -> Result<Capture, CaptureError> {
    let mut tx = super::read_only(
        client,
        IsolationLevel::ReadCommitted,
        limits.statement_timeout,
    )?;
    let row = tx.query_opt(CAPTURE_SQL, &[&zid, &math_env, &limits.projection_bytes])?;
    tx.commit()?;
    capture_of_row(row, zid, math_env, limits.projection_bytes)
}

/// Reads the capture of (`zid`, `math_env`) with the one statement, in a
/// transaction the caller holds (the admitting transaction of a math job,
/// whose bounds the caller sets), so the update a job is bound to is the one
/// committed when it was admitted.
pub fn read_capture_in(
    c: &mut impl GenericClient,
    zid: i32,
    math_env: &str,
    projection_bytes: i32,
) -> Result<Capture, CaptureError> {
    let row = c.query_opt(CAPTURE_SQL, &[&zid, &math_env, &projection_bytes])?;
    capture_of_row(row, zid, math_env, projection_bytes)
}

fn capture_of_row(
    row: Option<Row>,
    zid: i32,
    math_env: &str,
    projection_bytes: i32,
) -> Result<Capture, CaptureError> {
    let Some(row) = row else {
        return Err(CaptureError::Absent);
    };
    let math_tick: i64 = row.try_get("math_tick")?;
    let last_vote_timestamp: i64 = row.try_get("last_vote_timestamp")?;
    let caching_tick: i64 = row.try_get("caching_tick")?;
    let modified: Option<i64> = row.try_get("modified")?;
    let doc_bytes: i64 = row.try_get("doc_bytes")?;
    let doc: Option<String> = row.try_get("doc")?;
    if math_tick < 0 {
        return Err(CaptureError::Uncommitted { math_tick });
    }
    let Some(doc) = doc else {
        return Err(CaptureError::TooLarge {
            bytes: doc_bytes,
            limit: projection_bytes,
            math_tick,
        });
    };
    Capture::from_row(
        zid,
        math_env,
        math_tick,
        last_vote_timestamp,
        caching_tick,
        modified,
        &doc,
    )
}

impl Capture {
    /// A stored capture read back from its canonical bytes
    /// (`canonical_bytes`), refused unless the bytes are exactly that form.
    pub fn from_stored(bytes: &[u8]) -> Result<Self, CaptureError> {
        let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(bytes) else {
            return Err(STORED);
        };
        let int = |k: &str| o.get(k).and_then(Value::as_i64).ok_or(STORED);
        if o.get("schema").and_then(Value::as_str) != Some(CAPTURE_SCHEMA) {
            return Err(STORED);
        }
        let zid = i32::try_from(int("zid")?).map_err(|_| STORED)?;
        let math_env = o.get("math_env").and_then(Value::as_str).ok_or(STORED)?;
        let modified = match o.get("modified") {
            Some(Value::Null) => None,
            Some(v) => Some(v.as_i64().ok_or(STORED)?),
            None => return Err(STORED),
        };
        let projection = match o.get("projection") {
            Some(p @ Value::Object(_)) => p.to_string(),
            _ => return Err(STORED),
        };
        let capture = Self::from_row(
            zid,
            math_env,
            int("math_tick")?,
            int("last_vote_timestamp")?,
            int("caching_tick")?,
            modified,
            &projection,
        )?;
        if capture.canonical_bytes() != bytes {
            return Err(STORED);
        }
        Ok(capture)
    }

    /// The capture from one row's columns and its projection's JSON text, as
    /// the statement returns them.
    pub fn from_row(
        zid: i32,
        math_env: &str,
        math_tick: i64,
        last_vote_timestamp: i64,
        caching_tick: i64,
        modified: Option<i64>,
        projection: &str,
    ) -> Result<Self, CaptureError> {
        if math_tick < 0 {
            return Err(CaptureError::Uncommitted { math_tick });
        }
        let shape = |field| CaptureError::Shape {
            field,
            math_tick: Some(math_tick),
        };
        let Ok(Value::Object(projection)) = serde_json::from_str::<Value>(projection) else {
            return Err(shape("projection"));
        };
        if projection.len() != FIELDS.len() || FIELDS.iter().any(|k| !projection.contains_key(*k)) {
            return Err(shape("projection"));
        }
        let ids = |field| id_set(&projection, field).ok_or_else(|| shape(field));
        let moderated_out = ids("mod-out")?.into_iter().map(Tid).collect();
        let meta_tids = ids("meta-tids")?.into_iter().map(Tid).collect();
        let in_conv: BTreeSet<Pid> = ids("in-conv")?.into_iter().map(Pid).collect();
        // The list in its order (the Python engine's row order), refused as
        // the seed refuses it when it names a participant twice.
        let in_conv_order: Vec<Pid> = match projection.get("in-conv") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok()))
                .map(Pid)
                .collect(),
            _ => Vec::new(),
        };
        if in_conv_order.len() != in_conv.len() {
            return Err(shape("in-conv"));
        }
        Ok(Self {
            zid,
            math_env: math_env.to_owned(),
            math_tick,
            last_vote_timestamp,
            caching_tick,
            modified,
            moderated_out,
            meta_tids,
            in_conv,
            in_conv_order,
            projection,
        })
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

    pub fn caching_tick(&self) -> i64 {
        self.caching_tick
    }

    pub fn modified(&self) -> Option<i64> {
        self.modified
    }

    /// The moderated-out comments as the Python engine used them (`mod-out`;
    /// null, before moderation was applied, is the empty set).
    pub fn moderated_out(&self) -> &BTreeSet<Tid> {
        &self.moderated_out
    }

    /// The meta comments (`meta-tids`; null is the empty set).
    pub fn meta_tids(&self) -> &BTreeSet<Tid> {
        &self.meta_tids
    }

    /// The participants in the conversation's math (`in-conv`; null is empty).
    pub fn in_conv(&self) -> &BTreeSet<Pid> {
        &self.in_conv
    }

    /// The `in-conv` list in the order the document holds it (null is
    /// empty): the Python engine writes it in its matrix's row order, so it
    /// is that order restricted to the participants the k-means sees. A
    /// capture whose list holds anything but distinct integer ids is refused
    /// when it is read (`CaptureError::Shape`), never filtered here.
    pub fn in_conv_order(&self) -> &[Pid] {
        &self.in_conv_order
    }

    /// One field of the projection as read, by its name in `FIELDS`. A field
    /// the document lacks reads as JSON null, except `pca`, which is always
    /// `{"center": ..., "comps": ...}` with each part null when absent (so a
    /// document with no `pca` gives `{"center":null,"comps":null}`). `None`
    /// only for a name not in `FIELDS`.
    /// Every value is as stored: the fields in `SERVED_AXIS` are on the
    /// served axis, not the engine's.
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.projection.get(name)
    }

    /// `pca` as stored, served axis: `center` is on the served axis (the
    /// Python engine writes it through `emit_axis`); `comps` is as the engine
    /// computed it. Both are aligned to `tids`. Not converted here: the seed
    /// returns the centre to the engine's axis through the one axis function.
    pub fn pca_as_stored_served_axis(&self) -> Option<&Value> {
        self.projection.get("pca")
    }

    /// `base-clusters` as stored, served axis: `x` and `y` are on the served axis.
    pub fn base_clusters_as_stored_served_axis(&self) -> Option<&Value> {
        self.projection.get("base-clusters")
    }

    /// `group-clusters` as stored, served axis: each `center` is on the served axis.
    pub fn group_clusters_as_stored_served_axis(&self) -> Option<&Value> {
        self.projection.get("group-clusters")
    }

    /// The document's `tids`: the column order of `pca.center` and `pca.comps`.
    pub fn tids_as_stored(&self) -> Option<&Value> {
        self.projection.get("tids")
    }

    /// The projection's canonical bytes.
    pub fn projection_bytes(&self) -> Vec<u8> {
        canonical_json(&Value::Object(self.projection.clone()))
    }

    /// SHA-256 of the projection's canonical bytes.
    pub fn projection_digest(&self) -> String {
        sha256_hex(&self.projection_bytes())
    }

    /// The capture's canonical byte form: the row's columns and the
    /// projection, as canonical JSON. The stored input is these bytes.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        canonical_json(&json!({
            "schema": CAPTURE_SCHEMA,
            "zid": self.zid,
            "math_env": self.math_env,
            "math_tick": self.math_tick,
            "last_vote_timestamp": self.last_vote_timestamp,
            "caching_tick": self.caching_tick,
            "modified": self.modified,
            "projection": Value::Object(self.projection.clone()),
        }))
    }

    /// SHA-256 of the canonical bytes: the stored input's key.
    pub fn digest(&self) -> String {
        sha256_hex(&self.canonical_bytes())
    }

    /// The canonical source id naming the update:
    /// `tick:<math_tick>;capture:<digest>`. The digest covers the conversation,
    /// the label, T and the projection, so the id names all of them.
    pub fn source_id(&self) -> String {
        format!("tick:{};capture:{}", self.math_tick, self.digest())
    }
}

/// A list of integer ids, or null (the empty set). Anything else is refused
/// (none).
fn id_set(projection: &Map<String, Value>, field: &str) -> Option<BTreeSet<i32>> {
    match projection.get(field) {
        None | Some(Value::Null) => Some(BTreeSet::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok()))
            .collect(),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A projection as the statement builds it from a jsonb column: keys in
    /// jsonb's order, a space after each colon and comma.
    const PROJECTION: &str = r#"{"mod-out" : [7, 3], "meta-tids" : null, "in-conv" : [2, 1, 5], "tids" : [3, 7, 1], "pca" : {"center" : [0.25, -1.5e-05], "comps" : [[1.0, 0.0], [0.0, 1.0]]}, "base-clusters" : {"x": [0.5], "y": [-0.5], "id": [0], "count": [3], "members": [[1, 2, 5]]}, "group-clusters" : [{"id": 0, "members": [0], "center": [0.5, -0.5]}], "repness" : {"0": []}, "consensus" : {"agree": [], "disagree": []}}"#;

    /// The same document as the `/1` statement projected it, with the fields
    /// `LEFT_OUT` names, and the `/1` canonical bytes of it (pinned before
    /// `/2`).
    const PROJECTION_1: &str = r#"{"mod-out" : [7, 3], "meta-tids" : null, "in-conv" : [2, 1, 5], "tids" : [3, 7, 1], "pca" : {"center" : [0.25, -1.5e-05], "comps" : [[1.0, 0.0], [0.0, 1.0]]}, "base-clusters" : {"x": [0.5], "y": [-0.5], "id": [0], "count": [3], "members": [[1, 2, 5]]}, "group-clusters" : [{"id": 0, "members": [0], "center": [0.5, -0.5]}], "user-vote-counts" : {"1": 4, "2": 3, "5": 1}, "votes-base" : null, "repness" : {"0": []}, "consensus" : {"agree": [], "disagree": []}, "comment-priorities" : null}"#;
    const CANONICAL_1: &str = r#"{"caching_tick":9,"last_vote_timestamp":1700000000123,"math_env":"prod","math_tick":41,"modified":1700000000456,"projection":{"base-clusters":{"count":[3],"id":[0],"members":[[1,2,5]],"x":[0.5],"y":[-0.5]},"comment-priorities":null,"consensus":{"agree":[],"disagree":[]},"group-clusters":[{"center":[0.5,-0.5],"id":0,"members":[0]}],"in-conv":[2,1,5],"meta-tids":null,"mod-out":[7,3],"pca":{"center":[0.25,-0.000015],"comps":[[1.0,0.0],[0.0,1.0]]},"repness":{"0":[]},"tids":[3,7,1],"user-vote-counts":{"1":4,"2":3,"5":1},"votes-base":null},"schema":"polis-math-capture/1","zid":12}"#;

    fn capture(projection: &str) -> Capture {
        match Capture::from_row(
            12,
            "prod",
            41,
            1_700_000_000_123,
            9,
            Some(1_700_000_000_456),
            projection,
        ) {
            Ok(c) => c,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn capture_byte_form_and_digest_are_stable() {
        let a = capture(PROJECTION);
        // The same document as a json column would give it: other key order,
        // no spaces, numbers spelled differently.
        let reordered = r#"{"consensus":{"disagree":[],"agree":[]},"repness":{"0":[]},"group-clusters":[{"center":[0.50,-0.5],"members":[0],"id":0}],"base-clusters":{"members":[[1,2,5]],"count":[3],"id":[0],"y":[-0.5],"x":[0.5]},"pca":{"comps":[[1.0,0.0],[0.0,1.0]],"center":[0.25,-0.000015]},"tids":[3,7,1],"in-conv":[2,1,5],"meta-tids":null,"mod-out":[7,3]}"#;
        let b = capture(reordered);
        assert_eq!(a.canonical_bytes(), b.canonical_bytes());
        assert_eq!(a.digest(), b.digest());
        // Pinned: a change to the byte form is a change to every stored key.
        let text = String::from_utf8(a.canonical_bytes()).unwrap_or_default();
        assert_eq!(
            text,
            r#"{"caching_tick":9,"last_vote_timestamp":1700000000123,"math_env":"prod","math_tick":41,"modified":1700000000456,"projection":{"base-clusters":{"count":[3],"id":[0],"members":[[1,2,5]],"x":[0.5],"y":[-0.5]},"consensus":{"agree":[],"disagree":[]},"group-clusters":[{"center":[0.5,-0.5],"id":0,"members":[0]}],"in-conv":[2,1,5],"meta-tids":null,"mod-out":[7,3],"pca":{"center":[0.25,-0.000015],"comps":[[1.0,0.0],[0.0,1.0]]},"repness":{"0":[]},"tids":[3,7,1]},"schema":"polis-math-capture/2","zid":12}"#
        );
        assert_eq!(a.digest(), sha256_hex(text.as_bytes()));
        assert_eq!(a.digest().len(), 64);
        assert_eq!(a.source_id(), format!("tick:41;capture:{}", a.digest()));
        // Read back from its stored bytes, and only from exactly those.
        let back = Capture::from_stored(&a.canonical_bytes());
        assert!(back.as_ref().is_ok_and(|b| b == &a), "{back:?}");
        assert!(Capture::from_stored(text.replace(':', ": ").as_bytes()).is_err());
        // Every column is in the digest.
        let other = Capture::from_row(
            12,
            "prod",
            41,
            1_700_000_000_123,
            10,
            Some(1_700_000_000_456),
            PROJECTION,
        );
        assert!(other.is_ok_and(|o| o.digest() != a.digest()));
    }

    #[test]
    fn typed_sets_and_null_sets() {
        let a = capture(PROJECTION);
        let moderated_out: BTreeSet<Tid> = [Tid(3), Tid(7)].into_iter().collect();
        let in_conv: BTreeSet<Pid> = [Pid(1), Pid(2), Pid(5)].into_iter().collect();
        assert_eq!(a.moderated_out(), &moderated_out);
        assert!(a.meta_tids().is_empty());
        assert_eq!(a.in_conv(), &in_conv);
        assert_eq!(a.t(), 1_700_000_000_123);
        assert!(a.field("pca").is_some_and(|p| p["comps"].is_array()));
    }

    #[test]
    fn refusals() {
        assert!(matches!(
            Capture::from_row(1, "prod", -3, 0, 0, None, PROJECTION),
            Err(CaptureError::Uncommitted { math_tick: -3 })
        ));
        let bad = PROJECTION.replace(r#""mod-out" : [7, 3]"#, r#""mod-out" : ["7"]"#);
        assert!(matches!(
            Capture::from_row(1, "prod", 1, 0, 0, None, &bad),
            Err(CaptureError::Shape {
                field: "mod-out",
                math_tick: Some(1)
            })
        ));
        // An in-conv list that names a participant twice, as the seed
        // refuses it.
        let twice = PROJECTION.replace(r#""in-conv" : [2, 1, 5]"#, r#""in-conv" : [2, 1, 2, 5]"#);
        assert!(matches!(
            Capture::from_row(1, "prod", 1, 0, 0, None, &twice),
            Err(CaptureError::Shape {
                field: "in-conv",
                math_tick: Some(1)
            })
        ));
        let bad = PROJECTION.replace(r#""in-conv" : [2, 1, 5]"#, r#""in-conv" : [2, 1.5, 5]"#);
        assert!(matches!(
            Capture::from_row(1, "prod", 1, 0, 0, None, &bad),
            Err(CaptureError::Shape {
                field: "in-conv",
                ..
            })
        ));
        assert_eq!(
            capture(PROJECTION).in_conv_order(),
            &[Pid(2), Pid(1), Pid(5)]
        );
        let missing = PROJECTION.replace(r#""repness" : {"0": []}, "#, "");
        assert!(matches!(
            Capture::from_row(1, "prod", 1, 0, 0, None, &missing),
            Err(CaptureError::Shape {
                field: "projection",
                math_tick: Some(1)
            })
        ));
    }

    #[test]
    fn the_statement_names_every_field() {
        for field in FIELDS {
            assert!(CAPTURE_SQL.contains(&format!("'{field}'")), "{field}");
        }
        for field in LEFT_OUT {
            assert!(!CAPTURE_SQL.contains(&format!("'{field}'")), "{field}");
            assert!(!FIELDS.contains(&field), "{field}");
        }
    }

    #[test]
    fn the_kept_fields_are_byte_for_byte_the_first_forms() {
        let a = capture(PROJECTION);
        // The `/1` bytes with the left-out fields taken away and the schema
        // renamed are exactly the `/2` bytes: nothing kept changed.
        let Ok(Value::Object(mut first)) = serde_json::from_str::<Value>(CANONICAL_1) else {
            panic!("CANONICAL_1");
        };
        let Some(Value::Object(projection)) = first.get_mut("projection") else {
            panic!("projection");
        };
        for field in LEFT_OUT {
            assert!(projection.remove(field).is_some(), "{field}");
        }
        first.insert("schema".into(), json!(CAPTURE_SCHEMA));
        assert_eq!(
            canonical_json(&Value::Object(first.clone())),
            a.canonical_bytes()
        );
        // Field by field, against the projection the `/1` statement gave.
        let Ok(Value::Object(projection_1)) = serde_json::from_str::<Value>(PROJECTION_1) else {
            panic!("PROJECTION_1");
        };
        for field in FIELDS {
            assert_eq!(
                a.field(field).map(canonical_json),
                projection_1.get(field).map(canonical_json),
                "{field}"
            );
        }
        for field in LEFT_OUT {
            assert!(a.field(field).is_none(), "{field}");
        }
        // A `/1` projection is not a `/2` one, and the same kept fields under
        // the two schema names are two digests.
        assert!(matches!(
            Capture::from_row(12, "prod", 41, 1, 9, None, PROJECTION_1),
            Err(CaptureError::Shape {
                field: "projection",
                math_tick: Some(41)
            })
        ));
        assert_ne!(a.digest(), sha256_hex(CANONICAL_1.as_bytes()));
        first.insert("schema".into(), json!("polis-math-capture/1"));
        assert_ne!(
            sha256_hex(&canonical_json(&Value::Object(first))),
            a.digest()
        );
    }
}
