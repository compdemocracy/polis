//! Temporary, fail-closed interface to the pure blocs calculator. The input
//! types and compute signature match the numerical module; replace this path
//! alias when that module is integrated. No document can be fabricated here.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub run: String,
    pub selection: String,
    pub artifact_sha256: String,
    pub embedding_sha256: String,
    pub capture_ms: u64,
    pub math_tick: u64,
    pub input_sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TopicMembership {
    pub level: usize,
    pub cluster: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Statement {
    pub id: i64,
    pub text: String,
    pub position: [f64; 2],
    pub topics: Vec<TopicMembership>,
    pub embedding: Vec<f64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub id: i64,
    pub label: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    pub id: i64,
    pub group: Option<i64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SparseVote {
    pub person: i64,
    pub statement: i64,
    pub storage_value: i32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capture {
    pub schema: String,
    pub source: Source,
    pub storage_agree: i32,
    pub submitted_statements: usize,
    pub conversation_people: usize,
    pub groups: Option<Vec<Group>>,
    pub people: Vec<Person>,
    pub statements: Vec<Statement>,
    pub votes: Vec<SparseVote>,
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    MissingPrerequisite,
    InvalidInput,
    SizeRefusal,
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Refusal {
    pub kind: FailureKind,
    pub reason: String,
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}
impl std::error::Error for Refusal {}
/// Opaque until the real document implementation is integrated. The stub has
/// no successful return, so cannot publish a placeholder or a measured zero.
#[derive(Serialize)]
pub struct Document {
    #[serde(skip)]
    _private: (),
}

pub fn compute(_capture: &Capture) -> Result<Document, Refusal> {
    Err(Refusal {
        kind: FailureKind::MissingPrerequisite,
        reason: "blocs_compute_unavailable".into(),
    })
}

/// The calculator's closed visible embedding digest. The source-set receipt is
/// separately checked before this visible subset is derived.
pub fn embedding_digest(statements: &[Statement]) -> String {
    let mut rows: Vec<_> = statements.iter().collect();
    rows.sort_by_key(|s| s.id);
    let mut h = Sha256::new();
    h.update(b"polis-blocs.embeddings/1\0");
    for s in rows {
        h.update(s.id.to_be_bytes());
        h.update((s.embedding.len() as u64).to_be_bytes());
        for &x in &s.embedding {
            h.update(x.to_bits().to_be_bytes());
        }
    }
    format!("{:x}", h.finalize())
}
