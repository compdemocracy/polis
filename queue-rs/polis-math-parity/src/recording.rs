//! The recording: what one engine computed for one named output at every
//! update of one case, and the binding that says what made it. Format
//! `polis-parity-recording/1`, one JSON document:
//!
//! ```json
//! {"format": "polis-parity-recording/1",
//!  "output": "kmeans",
//!  "case": {"id": "made-up-small",
//!           "sha256": "<the SHA-256 of the case file's bytes>"},
//!  "binding": {"engine_commit": "<the 40-digit commit of the engine>",
//!              "lock_sha256": "<the SHA-256 of delphi/requirements.lock>",
//!              "platform": "x86_64-linux-glibc2.39", "blas": "openblas 0.3.27 Haswell",
//!              "threads": 1},
//!  "updates": [{"in-conv": [0, 1]}, {"in-conv": [0, 1, 2]}]}
//! ```
//!
//! `updates` holds one JSON value per update of the case's schedule, in
//! order, in the output's own shape (the comparer's rule table addresses its
//! parts by path). A float that is not finite is written as one of the
//! strings in [`crate::compare::NON_FINITE`] (JSON has no number for it);
//! [`crate::compare::float`] writes a float that way.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::case::LoadedCase;
use crate::is_sha256_hex;

/// The recording format this crate reads and writes.
pub const RECORDING_FORMAT: &str = "polis-parity-recording/1";

/// The name of one output (`pca`, `kmeans`, `repness`,
/// `comment-priorities`): lowercase letters, digits and `-`, starting with
/// a letter.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OutputName(String);

impl OutputName {
    pub fn new(name: &str) -> Result<Self, RecordingError> {
        let mut bytes = name.bytes();
        let first_ok = bytes.next().is_some_and(|b| b.is_ascii_lowercase());
        if first_ok && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            Ok(Self(name.to_owned()))
        } else {
            Err(RecordingError::Output(name.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for OutputName {
    type Error = RecordingError;
    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(&name)
    }
}

impl From<OutputName> for String {
    fn from(name: OutputName) -> Self {
        name.0
    }
}

impl fmt::Display for OutputName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The case a recording was made from: its id and the SHA-256 of its file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseRef {
    pub id: String,
    pub sha256: String,
}

/// What made a recording: the engine's commit (40 hexadecimal digits), the
/// SHA-256 of the lock file its Python packages were installed from, the
/// platform (its CPU architecture, operating system and, where known, C
/// library: `aarch64-linux-glibc2.41`, `x86_64-linux-glibc2.39`,
/// `aarch64-darwin`), the BLAS
/// library with its version and kernel, and the thread count BLAS ran with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub engine_commit: String,
    pub lock_sha256: String,
    pub platform: String,
    pub blas: String,
    pub threads: u32,
}

/// One output's recorded updates for one case, with their binding.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recording {
    pub output: OutputName,
    pub case: CaseRef,
    pub binding: Binding,
    pub updates: Vec<Value>,
}

/// Why a recording was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingError {
    Json(String),
    Format(String),
    Output(String),
    Case(String),
    Binding(String),
    /// The recording is not of this case, or not of every update of it.
    NotOfCase(String),
}

impl fmt::Display for RecordingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(e) => write!(f, "the recording is not JSON of its format: {e}"),
            Self::Format(s) => write!(f, "format {s:?} is not {RECORDING_FORMAT}"),
            Self::Output(s) => write!(
                f,
                "output {s:?} is not lowercase letters, digits and '-', starting with a letter"
            ),
            Self::Case(s) => write!(f, "case: {s}"),
            Self::Binding(s) => write!(f, "binding: {s}"),
            Self::NotOfCase(s) => write!(f, "not a recording of this case: {s}"),
        }
    }
}

impl std::error::Error for RecordingError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordingFile {
    format: String,
    output: OutputName,
    case: CaseRef,
    binding: Binding,
    updates: Vec<Value>,
}

impl Recording {
    /// A recording from its parts, checked.
    pub fn new(
        output: OutputName,
        case: CaseRef,
        binding: Binding,
        updates: Vec<Value>,
    ) -> Result<Self, RecordingError> {
        let recording = Self {
            output,
            case,
            binding,
            updates,
        };
        recording.check()?;
        Ok(recording)
    }

    /// Reads a recording file and checks it.
    pub fn from_json(bytes: &[u8]) -> Result<Self, RecordingError> {
        let file: RecordingFile =
            serde_json::from_slice(bytes).map_err(|e| RecordingError::Json(e.to_string()))?;
        if file.format != RECORDING_FORMAT {
            return Err(RecordingError::Format(file.format));
        }
        Self::new(file.output, file.case, file.binding, file.updates)
    }

    /// The recording file's bytes: one JSON document and a newline.
    pub fn to_json(&self) -> Result<String, RecordingError> {
        let file = RecordingFile {
            format: RECORDING_FORMAT.to_owned(),
            output: self.output.clone(),
            case: self.case.clone(),
            binding: self.binding.clone(),
            updates: self.updates.clone(),
        };
        let mut text =
            serde_json::to_string(&file).map_err(|e| RecordingError::Json(e.to_string()))?;
        text.push('\n');
        Ok(text)
    }

    /// That this recording is of `case` (its id and its file's SHA-256)
    /// and holds one value per update of its schedule.
    pub fn check_against(&self, case: &LoadedCase) -> Result<(), RecordingError> {
        if self.case.id != case.case.id {
            return Err(RecordingError::NotOfCase(format!(
                "it names case {:?}, this is {:?}",
                self.case.id, case.case.id
            )));
        }
        if self.case.sha256 != case.sha256 {
            return Err(RecordingError::NotOfCase(format!(
                "it names the case file {}, this one is {}",
                self.case.sha256, case.sha256
            )));
        }
        if self.updates.len() != case.case.schedule.len() {
            return Err(RecordingError::NotOfCase(format!(
                "{} updates recorded, the schedule has {}",
                self.updates.len(),
                case.case.schedule.len()
            )));
        }
        Ok(())
    }

    fn check(&self) -> Result<(), RecordingError> {
        if self.case.id.is_empty() {
            return Err(RecordingError::Case("no id".to_owned()));
        }
        if !is_sha256_hex(&self.case.sha256) {
            return Err(RecordingError::Case(format!(
                "{:?} is not a SHA-256",
                self.case.sha256
            )));
        }
        let b = &self.binding;
        let commit_ok = b.engine_commit.len() == 40
            && b.engine_commit
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        if !commit_ok {
            return Err(RecordingError::Binding(format!(
                "engine_commit {:?} is not a full commit (40 lowercase hexadecimal digits)",
                b.engine_commit
            )));
        }
        if !is_sha256_hex(&b.lock_sha256) {
            return Err(RecordingError::Binding(format!(
                "lock_sha256 {:?} is not a SHA-256",
                b.lock_sha256
            )));
        }
        if b.platform.is_empty() || b.blas.is_empty() {
            return Err(RecordingError::Binding(
                "platform and blas are named".to_owned(),
            ));
        }
        if b.threads == 0 {
            return Err(RecordingError::Binding("threads is at least 1".to_owned()));
        }
        Ok(())
    }
}
