//! The narrative exchange: a report's narratives written on the user's own
//! machine, with the user's own model, through the CLI
//! (`polis delphi narrative export` and `import`,
//! polis-cli/crates/polis/src/narrative.rs). Nothing here is served or
//! stored by this module; the routes and jobs that use it are built on it.
//!
//! - [`NarrativeInputs`]: the inputs answer
//!   (`GET /api/v3/delphi/narrative/inputs`), exactly what the CLI reads:
//!   the public ids, `export_id`, `input_digest`, `result_schema` (an
//!   object), and 1 to 99 sections, each with `request.system`,
//!   `request.messages[0].content`, `comments_xml` and `comments_csv` as
//!   strings. It declares its vote convention with the export convention of
//!   [`crate::votes`] (agree is the export sign, never the storage sign).
//! - [`NarrativeImport`]: the import body
//!   (`POST /api/v3/delphi/narrative/results`), field for field and limit for
//!   limit the Node schema "External agent narrative import v1"
//!   (server/src/routes/delphi/narrativeResultSchema.ts) and its validator
//!   (narrativeContract.ts): string lengths counted in UTF-16 code units, as
//!   JavaScript's `length` counts them; a number is an integer when
//!   JavaScript reads it as a safe integer (`1.0` and `1e0` are `1`); the
//!   1 MiB bound measured on the compact JSON. The shared accepted and refused
//!   bodies are server/__tests__/fixtures/narrative-import/cases.json, read by
//!   the tests here and by Node's. Rust is stricter in two places only: a
//!   duplicated key and a lone surrogate are refused (Node keeps the last key,
//!   and the surrogate). Every object of the body is read from a JSON object
//!   only: an array in its place is refused, as Node's schema refuses it
//!   (serde's derived reading would take the fields from the array in order).
//! - [`ImportReply`] and [`Refusal`]: the answers. A 202 (or 200 for a job
//!   the import already made) is `{job_id, state}`, never a top-level
//!   `status`, `error`, `ok` or `success` field, which the CLI reads as an
//!   error (polis-cli/crates/polis-client/src/lib.rs, `has_error`). No
//!   refusal is ever 404, which the CLI reads as "this site does not serve
//!   the agent path" (polis-cli/crates/polis/src/collective.rs, `unserved`):
//!   an unknown report or section is 422.
//! - [`PromptPackSpec`] and [`NarrativeImportSpec`]: the specifications of
//!   the two derived jobs (migration 000050's `pd_derived_admit`): the prompt
//!   pack, made from a topic run, and the narrative import, made from a pack.
//!   Each is named by its key, the SHA-256 of a canonical object written out
//!   by hand. Models, prompt versions and namers are data, never a closed
//!   list, so a new model needs no migration and no code change. Neither
//!   specification holds the importing account: a specification is the
//!   admission's `p_spec`, kept as the run's `config_effective.derived`,
//!   which the run-record read (`GET /api/v3/delphi/run`) gives to the
//!   conversation's moderators.
//! - [`NarrativeImportReceipt`]: the importing account, in a private
//!   receipt kept apart from the specification, as the collective exchange
//!   keeps its importer. It has no `Serialize` and its `Debug` does not
//!   print the account; where it is stored is decided with the schema.
use crate::delphi_job_result::{
    ModelName, NarrativeClause, NarrativeDocument, NarrativeParagraph, NarrativeSentence, Tid,
};
use crate::delphi_run::RunModels;
use crate::votes;
use crate::wire::{self, literal, required, text, Extra, Invalid};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU32;

/// The inputs route.
pub const INPUTS_PATH: &str = "/api/v3/delphi/narrative/inputs";
/// The import route.
pub const RESULTS_PATH: &str = "/api/v3/delphi/narrative/results";
/// The title of the import schema, as Node's file names it.
pub const IMPORT_SCHEMA_TITLE: &str = "External agent narrative import v1";
/// An import body, raw on the wire and compact once decoded (the CLI's bound
/// and Node's).
pub const MAX_IMPORT_BYTES: usize = 1024 * 1024;
/// One result's compact JSON (Node's storage limit).
pub const MAX_RESULT_BYTES: usize = 250_000;
/// Sections in one inputs answer, and results in one import.
pub const MAX_SECTIONS: usize = 99;
/// The inputs answer for a whole report, under the CLI's 8 MiB response bound.
pub const MAX_INPUTS_BYTES: usize = 6 * 1024 * 1024;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
/// The largest citation (int4).
const MAX_CITATION: i64 = 2_147_483_647;

// --- string rules ------------------------------------------------------------

/// JavaScript's `length`: UTF-16 code units.
pub(crate) fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}

fn length(name: &str, value: &str, min: usize, max: usize) -> Result<(), Invalid> {
    let n = js_length(value);
    if n < min || n > max {
        Err(Invalid(format!(
            "{name} is {min} to {max} UTF-16 code units, not {n}"
        )))
    } else {
        Ok(())
    }
}

/// `^[A-Za-z0-9]+$`, at most 100.
fn public_id(name: &str, value: &str) -> Result<(), Invalid> {
    length(name, value, 1, 100)?;
    if value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(Invalid(format!("{name} is letters and digits only")))
    }
}

/// `^[A-Za-z0-9_-]+$`, at most 300.
fn section_name(name: &str, value: &str) -> Result<(), Invalid> {
    length(name, value, 1, 300)?;
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(())
    } else {
        Err(Invalid(format!(
            "{name} is letters, digits, underscores and hyphens only"
        )))
    }
}

/// `^[A-Za-z0-9][A-Za-z0-9._:/ -]*$`, at most 100: a model, a runner or a
/// prompt version, named by whoever ran it.
fn label(name: &str, value: &str) -> Result<(), Invalid> {
    length(name, value, 1, 100)?;
    let mut bytes = value.bytes();
    let first = bytes.next().is_some_and(|b| b.is_ascii_alphanumeric());
    if first && bytes.all(|b| b.is_ascii_alphanumeric() || b"._:/ -".contains(&b)) {
        Ok(())
    } else {
        Err(Invalid(format!(
            "{name} starts with a letter or digit and holds only letters, digits and . _ : / space -"
        )))
    }
}

/// `^external_<lowercase version 4 uuid>$`.
fn export_id(name: &str, value: &str) -> Result<(), Invalid> {
    let ok = value.strip_prefix("external_").is_some_and(|uuid| {
        uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                14 => b == b'4',
                19 => b"89ab".contains(&b),
                _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
            })
    });
    if ok {
        Ok(())
    } else {
        Err(Invalid(format!(
            "{name} is external_ and a lowercase version 4 uuid"
        )))
    }
}

fn short_text(name: &str, value: &str) -> Result<(), Invalid> {
    length(name, value, 1, 100)
}
fn title_text(name: &str, value: &str) -> Result<(), Invalid> {
    length(name, value, 1, 500)
}
fn clause_text(name: &str, value: &str) -> Result<(), Invalid> {
    length(name, value, 1, 4000)
}

text!(
    /// A conversation's or report's public id (never zid or rid).
    PublicId,
    public_id
);
text!(
    /// `external_` and a version 4 uuid: one export of a pack.
    ExportId,
    export_id
);
text!(
    /// 64 lowercase hex digits.
    Sha256Hex,
    wire::sha256_hex
);
text!(
    /// A narrative section (`group_informed_consensus`, `<job>_<layer>_<cluster>`).
    SectionName,
    section_name
);
text!(
    /// A model, runner or prompt version as its user names it: data, never
    /// a closed list.
    Label,
    label
);
text!(DocumentId, short_text);
text!(DocumentTitle, title_text);
text!(ClauseText, clause_text);
text!(
    /// A job id: a lowercase uuid.
    JobId,
    wire::uuid
);
text!(
    /// The queue env a job runs in.
    Env,
    wire::non_empty
);

// --- numbers and lists -------------------------------------------------------

/// A JSON number JavaScript reads as a safe integer.
fn safe_integer<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    struct Safe;
    impl Visitor<'_> for Safe {
        type Value = i64;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a safe integer")
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<i64, E> {
            i64::try_from(v)
                .ok()
                .filter(|v| *v <= MAX_SAFE_INTEGER)
                .ok_or_else(|| E::custom("not a safe integer"))
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<i64, E> {
            if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&v) {
                Ok(v)
            } else {
                Err(E::custom("not a safe integer"))
            }
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<i64, E> {
            if v.is_finite() && v.fract() == 0.0 && v.abs() <= MAX_SAFE_INTEGER as f64 {
                Ok(v as i64)
            } else {
                Err(E::custom("not a safe integer"))
            }
        }
    }
    deserializer.deserialize_any(Safe)
}

/// `schema_version`: always 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchemaVersion;
impl Serialize for SchemaVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(1)
    }
}
impl<'de> Deserialize<'de> for SchemaVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match safe_integer(deserializer)? {
            1 => Ok(SchemaVersion),
            _ => Err(de::Error::custom("schema_version is 1")),
        }
    }
}

/// A cited comment id, 0 to 2147483647.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Citation(u32);
impl Citation {
    pub fn new(value: u32) -> Result<Self, Invalid> {
        if i64::from(value) <= MAX_CITATION {
            Ok(Self(value))
        } else {
            Err(Invalid(format!("citation {value} is past {MAX_CITATION}")))
        }
    }
    pub fn tid(self) -> Tid {
        Tid::new(self.0)
    }
}
impl<'de> Deserialize<'de> for Citation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let n = safe_integer(deserializer)?;
        if (0..=MAX_CITATION).contains(&n) {
            Ok(Self(n as u32))
        } else {
            Err(de::Error::custom("a citation is 0 to 2147483647"))
        }
    }
}

/// A list of `MIN` to `MAX` items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Bounded<T, const MIN: usize, const MAX: usize>(Vec<T>);
impl<T, const MIN: usize, const MAX: usize> Bounded<T, MIN, MAX> {
    pub fn new(items: Vec<T>) -> Result<Self, Invalid> {
        if (MIN..=MAX).contains(&items.len()) {
            Ok(Self(items))
        } else {
            Err(Invalid(format!(
                "{MIN} to {MAX} items, not {}",
                items.len()
            )))
        }
    }
    pub fn as_slice(&self) -> &[T] {
        &self.0
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl<'de, T: Deserialize<'de>, const MIN: usize, const MAX: usize> Deserialize<'de>
    for Bounded<T, MIN, MAX>
{
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(Vec::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

// --- the vote convention and the result schema --------------------------------

const DECLARATION_PREFIX: &str = "# vote-convention: ";

/// The export convention's declaration without its CSV comment prefix, from
/// [`votes::EXPORT_DECLARATION`]: no sign is written here.
pub fn export_vote_convention() -> &'static str {
    votes::EXPORT_DECLARATION
        .strip_prefix(DECLARATION_PREFIX)
        .expect("the export declaration starts with its prefix")
}

/// The vote convention an inputs answer declares: always the export one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportVoteConvention;
impl Serialize for ExportVoteConvention {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(export_vote_convention())
    }
}
impl<'de> Deserialize<'de> for ExportVoteConvention {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if String::deserialize(deserializer)? == export_vote_convention() {
            Ok(Self)
        } else {
            Err(de::Error::custom(
                "narrative inputs declare only the export vote convention",
            ))
        }
    }
}

/// The JSON Schema of the import, as the inputs answer serves it: equal to
/// Node's narrativeResultSchema.ts (the tests compare it with
/// server/__tests__/fixtures/narrative-import/schema.json, which Node's test
/// compares with the TypeScript).
pub fn import_schema() -> Value {
    let text = |min: u32, max: u32| json!({"type": "string", "minLength": min, "maxLength": max});
    let list = |min: u32, max: u32, items: Value| json!({"type": "array", "minItems": min, "maxItems": max, "items": items});
    let object = |required: &[&str], properties: Value| json!({"type": "object", "additionalProperties": false, "required": required, "properties": properties});
    let clause = object(
        &["text", "citations"],
        json!({
            "text": text(1, 4000),
            "citations": list(0, 100, json!({"type": "integer", "minimum": 0, "maximum": MAX_CITATION})),
        }),
    );
    let sentence = object(&["clauses"], json!({"clauses": list(1, 30, clause)}));
    let paragraph = object(
        &["id", "title", "sentences"],
        json!({"id": text(1, 100), "title": text(1, 500), "sentences": list(1, 30, sentence)}),
    );
    let document = object(
        &["id", "title", "paragraphs"],
        json!({"id": text(1, 100), "title": text(1, 500), "paragraphs": list(1, 20, paragraph)}),
    );
    let section =
        json!({"type": "string", "minLength": 1, "maxLength": 300, "pattern": "^[A-Za-z0-9_-]+$"});
    let result = object(
        &["section", "report_data"],
        json!({"section": section, "report_data": document}),
    );
    let public =
        json!({"type": "string", "minLength": 1, "maxLength": 100, "pattern": "^[A-Za-z0-9]+$"});
    let mut schema = object(
        &[
            "schema_version",
            "conversation_id",
            "report_id",
            "export_id",
            "input_digest",
            "section",
            "model",
            "results",
        ],
        json!({
            "schema_version": {"type": "integer", "enum": [1]},
            "conversation_id": public,
            "report_id": public,
            "export_id": {
                "type": "string", "minLength": 1, "maxLength": 45,
                "pattern": "^external_[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
            },
            "input_digest": {"type": "string", "minLength": 1, "maxLength": 64, "pattern": "^[0-9a-f]{64}$"},
            "section": {"type": ["string", "null"], "maxLength": 300, "pattern": "^[A-Za-z0-9_-]+$"},
            "model": {"type": "string", "minLength": 1, "maxLength": 100, "pattern": "^[A-Za-z0-9][A-Za-z0-9._:/ -]*$"},
            "results": list(1, MAX_SECTIONS as u32, result),
        }),
    );
    schema["$schema"] = json!("http://json-schema.org/draft-07/schema#");
    schema["title"] = json!(IMPORT_SCHEMA_TITLE);
    schema
}

/// `result_schema`: always [`import_schema`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResultSchema;
impl Serialize for ResultSchema {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        import_schema().serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for ResultSchema {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if Value::deserialize(deserializer)? == import_schema() {
            Ok(Self)
        } else {
            Err(de::Error::custom("result_schema is the import schema v1"))
        }
    }
}

// --- who named the topics ------------------------------------------------------

/// Who named the topic run's topics. Keyword names are allowed and recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TopicNamer {
    /// A model named them, as the run recorded it (`RunModels.topic_names`).
    Model { model: ModelName },
    /// No model named them; the names are keywords.
    Keywords {},
}
impl TopicNamer {
    /// From the run's record: its naming model, else keywords when the run
    /// holds keyword names, else nothing (a run with no names is refused).
    pub fn from_run(models: &RunModels, has_keyword_names: bool) -> Option<Self> {
        match (&models.topic_names, has_keyword_names) {
            (Some(model), _) => Some(Self::Model {
                model: model.clone(),
            }),
            (None, true) => Some(Self::Keywords {}),
            (None, false) => None,
        }
    }
}

// --- the inputs answer -------------------------------------------------------------

literal!(UserRole, "user");

/// The one message of a section's request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptMessage {
    pub role: UserRole,
    pub content: String,
}

/// A section's model request, as the user's model is to be called with it.
/// It names no model (the user chooses one) and carries no internal metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptRequest {
    pub system: String,
    pub messages: Bounded<PromptMessage, 1, 1>,
    pub max_tokens: u32,
}

/// One section of a pack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSection {
    pub section: SectionName,
    pub request: PromptRequest,
    pub comments_xml: String,
    pub comments_csv: String,
    /// The comment ids a clause of this section may cite.
    pub citation_ids: Vec<Tid>,
}

/// The inputs answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NarrativeInputs {
    pub schema_version: SchemaVersion,
    pub conversation_id: PublicId,
    pub report_id: PublicId,
    pub export_id: ExportId,
    pub input_digest: Sha256Hex,
    /// The prompt pack job these inputs were sealed by.
    pub pack_job_id: JobId,
    pub topic_namer: TopicNamer,
    pub vote_convention: ExportVoteConvention,
    pub result_schema: ResultSchema,
    pub sections: Bounded<InputSection, 1, MAX_SECTIONS>,
}

/// Whether a pack's sections can be served: one section up to
/// [`MAX_INPUTS_BYTES`]; a whole report up to [`MAX_SECTIONS`] sections and
/// [`MAX_INPUTS_BYTES`] in all. `section_bytes` are the sections served.
pub fn check_inputs_size(section_bytes: &[usize], one_section: bool) -> Result<(), Refusal> {
    if section_bytes.iter().any(|n| *n > MAX_INPUTS_BYTES) {
        return Err(Refusal::new(
            RefusalCode::SectionTooLarge,
            "A section exceeds 6 MiB; it cannot be exported.",
        ));
    }
    let total: usize = section_bytes.iter().sum();
    if !one_section && (section_bytes.len() > MAX_SECTIONS || total > MAX_INPUTS_BYTES) {
        return Err(Refusal::new(
            RefusalCode::InputsTooLarge,
            "The report's inputs exceed 99 sections or 6 MiB; export one --section at a time.",
        ));
    }
    Ok(())
}

// --- objects only -------------------------------------------------------------

/// A struct read from a JSON object and from nothing else.
///
/// serde's derived `Deserialize` also reads a struct from a JSON array, its
/// fields in order (`["x",[1]]` as a clause); a JSON Schema `"type":
/// "object"` refuses that. A type that must agree with such a schema derives
/// its field reading on a private twin with `#[serde(remote = "...")]` (or on
/// itself, with `remote = "Self"`, when it is private) and gets its
/// `Deserialize` from [`object_only!`], which reads only a map
/// (`deserialize_map`, whose visitor has no `visit_seq`).
pub(crate) trait FromObject<'de>: Sized {
    /// What an error says was expected instead.
    const EXPECTING: &'static str;
    /// The derived field reading, given the object's map.
    fn from_object<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error>;
}

/// Reads `T` from a JSON object; anything else is "invalid type".
pub(crate) fn read_object<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    T: FromObject<'de>,
    D: Deserializer<'de>,
{
    struct Only<T>(PhantomData<T>);
    impl<'de, T: FromObject<'de>> Visitor<'de> for Only<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(T::EXPECTING)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::from_object(de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Only(PhantomData))
}

/// `Deserialize` for `$ty` from a JSON object only, its fields read by
/// `$fields::deserialize` (the inherent function `#[serde(remote = ...)]`
/// derives).
macro_rules! object_only {
    ($ty:ident $(<$lt:lifetime>)? => $fields:ident, $expecting:literal) => {
        impl<'de $(: $lt, $lt)?> $crate::delphi_narrative_exchange::FromObject<'de> for $ty $(<$lt>)? {
            const EXPECTING: &'static str = $expecting;
            fn from_object<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                $fields::deserialize(deserializer)
            }
        }
        impl<'de $(: $lt, $lt)?> serde::Deserialize<'de> for $ty $(<$lt>)? {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::delphi_narrative_exchange::read_object(deserializer)
            }
        }
    };
}
pub(crate) use object_only;

// --- the import body ---------------------------------------------------------------

// Every object of the body is read from a JSON object only, as Node's schema
// requires (`"type": "object"` at every level): each type's fields are read
// by a private twin (`remote`), and its `Deserialize` is `object_only!`'s,
// which refuses an array where serde's derived reading would take one.

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportClause {
    pub text: ClauseText,
    pub citations: Bounded<Citation, 0, 100>,
}
#[derive(Deserialize)]
#[serde(remote = "ImportClause", deny_unknown_fields)]
struct ImportClauseFields {
    text: ClauseText,
    citations: Bounded<Citation, 0, 100>,
}
object_only!(ImportClause => ImportClauseFields, "an object (a clause)");

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportSentence {
    pub clauses: Bounded<ImportClause, 1, 30>,
}
#[derive(Deserialize)]
#[serde(remote = "ImportSentence", deny_unknown_fields)]
struct ImportSentenceFields {
    clauses: Bounded<ImportClause, 1, 30>,
}
object_only!(ImportSentence => ImportSentenceFields, "an object (a sentence)");

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportParagraph {
    pub id: DocumentId,
    pub title: DocumentTitle,
    pub sentences: Bounded<ImportSentence, 1, 30>,
}
#[derive(Deserialize)]
#[serde(remote = "ImportParagraph", deny_unknown_fields)]
struct ImportParagraphFields {
    id: DocumentId,
    title: DocumentTitle,
    sentences: Bounded<ImportSentence, 1, 30>,
}
object_only!(ImportParagraph => ImportParagraphFields, "an object (a paragraph)");

/// One cited document, stricter than the stored [`NarrativeDocument`]: every
/// field required, none added.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportDocument {
    pub id: DocumentId,
    pub title: DocumentTitle,
    pub paragraphs: Bounded<ImportParagraph, 1, 20>,
}
#[derive(Deserialize)]
#[serde(remote = "ImportDocument", deny_unknown_fields)]
struct ImportDocumentFields {
    id: DocumentId,
    title: DocumentTitle,
    paragraphs: Bounded<ImportParagraph, 1, 20>,
}
object_only!(ImportDocument => ImportDocumentFields, "an object (a document)");
impl ImportDocument {
    /// The same document as the stored type; no field is lost.
    pub fn to_document(&self) -> NarrativeDocument {
        NarrativeDocument {
            id: Some(self.id.as_str().to_owned()),
            title: Some(self.title.as_str().to_owned()),
            paragraphs: self
                .paragraphs
                .as_slice()
                .iter()
                .map(|p| NarrativeParagraph {
                    id: Some(p.id.as_str().to_owned()),
                    title: Some(p.title.as_str().to_owned()),
                    sentences: p
                        .sentences
                        .as_slice()
                        .iter()
                        .map(|s| NarrativeSentence {
                            clauses: s
                                .clauses
                                .as_slice()
                                .iter()
                                .map(|c| NarrativeClause {
                                    text: c.text.as_str().to_owned(),
                                    citations: c
                                        .citations
                                        .as_slice()
                                        .iter()
                                        .map(|n| n.tid())
                                        .collect(),
                                    extra: Extra::new(),
                                })
                                .collect(),
                            extra: Extra::new(),
                        })
                        .collect(),
                    extra: Extra::new(),
                })
                .collect(),
            extra: Extra::new(),
        }
    }
    fn citations(&self) -> impl Iterator<Item = Citation> + '_ {
        self.paragraphs.as_slice().iter().flat_map(|p| {
            p.sentences.as_slice().iter().flat_map(|s| {
                s.clauses
                    .as_slice()
                    .iter()
                    .flat_map(|c| c.citations.as_slice().iter().copied())
            })
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportResult {
    pub section: SectionName,
    pub report_data: ImportDocument,
}
#[derive(Deserialize)]
#[serde(remote = "ImportResult", deny_unknown_fields)]
struct ImportResultFields {
    section: SectionName,
    report_data: ImportDocument,
}
object_only!(ImportResult => ImportResultFields, "an object (a result)");

/// A pack section as an import is checked against it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedSection {
    pub section: SectionName,
    pub citation_ids: Vec<Tid>,
}

/// The import body, "External agent narrative import v1".
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NarrativeImport {
    pub schema_version: SchemaVersion,
    pub conversation_id: PublicId,
    pub report_id: PublicId,
    pub export_id: ExportId,
    pub input_digest: Sha256Hex,
    /// The one section exported, or `null` for a whole report.
    pub section: Option<SectionName>,
    /// The model as its user names it.
    pub model: Label,
    pub results: Bounded<ImportResult, 1, MAX_SECTIONS>,
}
#[derive(Deserialize)]
#[serde(remote = "NarrativeImport", deny_unknown_fields)]
struct NarrativeImportFields {
    schema_version: SchemaVersion,
    conversation_id: PublicId,
    report_id: PublicId,
    export_id: ExportId,
    input_digest: Sha256Hex,
    #[serde(deserialize_with = "required")]
    section: Option<SectionName>,
    model: Label,
    results: Bounded<ImportResult, 1, MAX_SECTIONS>,
}
object_only!(NarrativeImport => NarrativeImportFields, "an object (the import)");
impl NarrativeImport {
    /// The route's order: the raw body bounded (413), decoded to the type and
    /// its compact JSON bounded (422), as Node's `validateImport` does.
    pub fn decode(body: &[u8]) -> Result<Self, Refusal> {
        if body.len() > MAX_IMPORT_BYTES {
            return Err(Refusal::new(
                RefusalCode::BodyTooLarge,
                "Narrative JSON exceeds 1 MiB.",
            ));
        }
        let import: Self = serde_json::from_slice(body).map_err(|e| {
            let message: String = format!("Import does not match {IMPORT_SCHEMA_TITLE}: {e}")
                .chars()
                .take(300)
                .collect();
            Refusal::new(RefusalCode::InvalidNarrative, message)
        })?;
        if compact_bytes(&import) > MAX_IMPORT_BYTES {
            return Err(Refusal::new(
                RefusalCode::InvalidNarrative,
                "Import exceeds 1 MiB",
            ));
        }
        Ok(import)
    }

    /// Node's `validateResults`: the results cover exactly the exported
    /// sections, once each, cite only their section's comments, and each
    /// fits the storage limit.
    pub fn check_results(&self, exported: &[ExportedSection]) -> Result<(), Refusal> {
        let invalid = |message: &str| Err(Refusal::new(RefusalCode::InvalidNarrative, message));
        let expected: HashMap<&str, &ExportedSection> =
            exported.iter().map(|s| (s.section.as_str(), s)).collect();
        if self.results.len() != expected.len() {
            return invalid("Results must cover exactly the exported sections");
        }
        let mut seen = HashSet::new();
        for result in self.results.as_slice() {
            let Some(section) = expected
                .get(result.section.as_str())
                .filter(|_| seen.insert(result.section.as_str()))
            else {
                return invalid("Unknown or duplicate section");
            };
            let allowed: HashSet<Tid> = section.citation_ids.iter().copied().collect();
            if result
                .report_data
                .citations()
                .any(|c| !allowed.contains(&c.tid()))
            {
                return invalid("Citation is not in the exported section");
            }
            if compact_bytes(result) > MAX_RESULT_BYTES {
                return invalid("Section exceeds storage limit");
            }
        }
        Ok(())
    }

    /// The SHA-256 of the results' canonical JSON (Node's `digest`): the
    /// document's identity in its job's key.
    pub fn document_sha256(&self) -> Sha256Hex {
        let value = serde_json::to_value(self.results.as_slice()).expect("results are JSON");
        Sha256Hex::new(sha256_hex(canonical_json(&value).as_bytes())).expect("a SHA-256 is hex")
    }
}

pub(crate) fn compact_bytes<T: Serialize>(value: &T) -> usize {
    wire::to_json(value).map_or(usize::MAX, |s| s.len())
}

/// Node's `canonical`: keys sorted by UTF-16 code units, no white space,
/// scalars as `JSON.stringify` writes them.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let entries: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::from(k.as_str()), canonical_json(&map[k])))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => other.to_string(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// --- the answers -------------------------------------------------------------------

/// A derived job's state, as the admission reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Dead,
    Cancelled,
}

/// The import's answer body: the narrative job and its state. No `status`,
/// `error`, `ok` or `success` field, ever.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportReply {
    pub job_id: JobId,
    pub state: JobState,
}

/// An admitted import: a new job (202) or the job the same import already
/// made (200).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    Enqueued(ImportReply),
    Existing(ImportReply),
}
impl Admission {
    pub fn status(&self) -> u16 {
        match self {
            Self::Enqueued(_) => 202,
            Self::Existing(_) => 200,
        }
    }
    pub fn reply(&self) -> &ImportReply {
        match self {
            Self::Enqueued(r) | Self::Existing(r) => r,
        }
    }
}

/// Why a request was refused. Nothing is admitted or written for any.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefusalCode {
    /// No signed-in account.
    AuthRequired,
    /// Not the conversation's owner, and not on the admin list.
    OwnerRequired,
    /// The conversation's owner, without the Polis 2 permission. Its code is
    /// not one the CLI knows, so the CLI does not replace this refusal with
    /// its owner guidance ("sign in as the conversation owner"); it prints
    /// the server's code and message.
    PermissionRequired,
    /// No such report, or the report is another conversation's.
    ReportNotFound,
    /// No such section in the report's pack.
    SectionNotFound,
    /// The report has no sealed prompt pack yet.
    InputsNotReady,
    /// A whole report over 99 sections or 6 MiB: export one section.
    InputsTooLarge,
    /// One section over 6 MiB.
    SectionTooLarge,
    /// The raw import body is over 1 MiB.
    BodyTooLarge,
    /// The body is not the import schema, or its results do not fit the pack.
    InvalidNarrative,
    /// `export_id` or `input_digest` is not the sealed pack's: the inputs
    /// are stale, and the CLI's guidance is to export them again.
    StaleInputs,
    /// The admission refused the pack as a source (missing, another env or
    /// conversation, not succeeded).
    SourceRefused,
    /// The import's key is held by a job with another specification.
    ImportConflict,
    /// This exact narrative (the same pack, section, model and document) is
    /// already imported, by another account. The key does not name the
    /// account, so the admission finds the existing job and the receipt
    /// names another importer ([`NarrativeImportReceipt::check_importer`]).
    AlreadyImported,
    /// The inputs route's pool or store could not answer.
    InputsUnavailable,
    /// The results route's pool or the queue could not confirm the import.
    StorageUnavailable,
}
impl RefusalCode {
    pub const ALL: [Self; 16] = [
        Self::AuthRequired,
        Self::OwnerRequired,
        Self::PermissionRequired,
        Self::ReportNotFound,
        Self::SectionNotFound,
        Self::InputsNotReady,
        Self::InputsTooLarge,
        Self::SectionTooLarge,
        Self::BodyTooLarge,
        Self::InvalidNarrative,
        Self::StaleInputs,
        Self::SourceRefused,
        Self::ImportConflict,
        Self::AlreadyImported,
        Self::InputsUnavailable,
        Self::StorageUnavailable,
    ];
    /// The HTTP status. Never 404.
    pub fn status(self) -> u16 {
        match self {
            Self::AuthRequired => 401,
            Self::OwnerRequired | Self::PermissionRequired => 403,
            Self::BodyTooLarge => 413,
            Self::ImportConflict | Self::AlreadyImported => 409,
            Self::InputsUnavailable | Self::StorageUnavailable => 503,
            Self::ReportNotFound
            | Self::SectionNotFound
            | Self::InputsNotReady
            | Self::InputsTooLarge
            | Self::SectionTooLarge
            | Self::InvalidNarrative
            | Self::StaleInputs
            | Self::SourceRefused => 422,
        }
    }
    /// The wire code, in the spelling of the collective exchange's codes.
    /// Where the CLI already knows a code for the meaning
    /// ([`crate::upstream`], its narrative list), that code is used, and the
    /// CLI shows its own guidance for it. A code it does not know is printed
    /// with the server's message under the CLI's status guidance.
    pub fn code(self) -> &'static str {
        match self {
            Self::AuthRequired => "AUTH_REQUIRED",
            Self::OwnerRequired => "OWNER_REQUIRED",
            Self::PermissionRequired => "NARRATIVE_NOT_PERMITTED",
            Self::ReportNotFound => "REPORT_NOT_FOUND",
            Self::SectionNotFound => "SECTION_NOT_FOUND",
            Self::InputsNotReady => "NARRATIVE_INPUTS_NOT_READY",
            Self::InputsTooLarge => "NARRATIVE_INPUTS_TOO_LARGE",
            Self::SectionTooLarge => "NARRATIVE_SECTION_TOO_LARGE",
            Self::BodyTooLarge => "NARRATIVE_TOO_LARGE",
            Self::InvalidNarrative => "INVALID_NARRATIVE",
            Self::StaleInputs => "STALE_NARRATIVE_INPUTS",
            Self::SourceRefused => "NARRATIVE_SOURCE_REFUSED",
            Self::ImportConflict => "IMPORT_CONFLICT",
            Self::AlreadyImported => "NARRATIVE_ALREADY_IMPORTED",
            Self::InputsUnavailable => "NARRATIVE_INPUTS_UNAVAILABLE",
            Self::StorageUnavailable => "NARRATIVE_STORAGE_UNAVAILABLE",
        }
    }
}

literal!(ErrorStatus, "error");

/// A refusal; its body is `{status: "error", code, message}`, as the
/// collective exchange answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: RefusalCode,
    pub message: String,
}
impl Refusal {
    pub fn new(code: RefusalCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn status(&self) -> u16 {
        self.code.status()
    }
    /// The owner of the conversation, without the Polis 2 permission.
    pub fn permission_required() -> Self {
        Self::new(
            RefusalCode::PermissionRequired,
            "You own this conversation, but this account does not have the Polis 2 permission that importing narratives needs. Nothing was imported.",
        )
    }
    /// The identical narrative, already imported by another account.
    pub fn already_imported() -> Self {
        Self::new(
            RefusalCode::AlreadyImported,
            "This exact narrative is already imported: the same document and model, for the same export and section. Nothing was changed; view the existing narrative.",
        )
    }
    /// A one-word refusal of `pd_derived_admit` about the source.
    pub fn from_admission_word(word: &str) -> Option<Self> {
        matches!(
            word,
            "source_missing" | "source_env" | "source_conversation" | "source_not_succeeded"
        )
        .then(|| {
            Self::new(
                RefusalCode::SourceRefused,
                format!("The prompt pack cannot be used ({word}); export again."),
            )
        })
    }
}
impl Serialize for Refusal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            status: ErrorStatus,
            code: &'static str,
            message: &'a str,
        }
        Body {
            status: ErrorStatus,
            code: self.code.code(),
            message: &self.message,
        }
        .serialize(serializer)
    }
}

// --- the derived-job specifications -------------------------------------------------

/// The schema of a stored derived specification (as the topic map's).
pub const SPEC_SCHEMA: &str = "polis-derived/1";
/// The schema of the object whose hash is a derived key.
pub const KEY_SCHEMA: &str = "polis-derived.key/1";
/// The prompt pack's operation and its version.
pub const PACK_OPERATION: &str = "narrative_prompt_pack";
pub const PACK_VERSION: u32 = 1;
/// The narrative import's operation and its version.
pub const IMPORT_OPERATION: &str = "narrative_import";
pub const IMPORT_VERSION: u32 = 1;

literal!(SpecSchema, "polis-derived/1");
literal!(PackOperation, "narrative_prompt_pack");
literal!(ImportOperation, "narrative_import");

fn quoted(s: &str) -> String {
    Value::from(s).to_string()
}

/// The prompts a pack was built with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptIdentity {
    /// The prompt version, as the pack step names it.
    pub version: Label,
    /// The SHA-256 of the prompt files.
    pub sha256: Sha256Hex,
}

/// The topic run a pack is made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicRunSource {
    pub job_id: JobId,
    pub conversation_id: PublicId,
    pub report_id: PublicId,
}

/// The prompt pack's specification. Its key names the topic run, the env
/// and the prompts; the namer is recorded from the run, never part of the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptPackSpec {
    pub version: u32,
    pub env: Env,
    pub source: TopicRunSource,
    pub topic_namer: TopicNamer,
    pub prompt: PromptIdentity,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackWire {
    schema: SpecSchema,
    key: Sha256Hex,
    operation: PackOperation,
    version: u32,
    env: Env,
    source: TopicRunSource,
    topic_namer: TopicNamer,
    prompt: PromptIdentity,
    vote_convention: ExportVoteConvention,
}

impl PromptPackSpec {
    /// The canonical object whose SHA-256 is the key.
    pub fn key_object(&self) -> String {
        format!(
            "{{\"env\":{},\"operation\":{},\"prompt_sha256\":{},\"prompt_version\":{},\"schema\":{},\"source_job_id\":{},\"version\":{}}}",
            quoted(self.env.as_str()),
            quoted(PACK_OPERATION),
            quoted(self.prompt.sha256.as_str()),
            quoted(self.prompt.version.as_str()),
            quoted(KEY_SCHEMA),
            quoted(self.source.job_id.as_str()),
            self.version
        )
    }
    pub fn key(&self) -> Sha256Hex {
        Sha256Hex::new(sha256_hex(self.key_object().as_bytes())).expect("a SHA-256 is hex")
    }
}
impl Serialize for PromptPackSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PackWire {
            schema: SpecSchema,
            key: self.key(),
            operation: PackOperation,
            version: self.version,
            env: self.env.clone(),
            source: self.source.clone(),
            topic_namer: self.topic_namer.clone(),
            prompt: self.prompt.clone(),
            vote_convention: ExportVoteConvention,
        }
        .serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for PromptPackSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let w = PackWire::deserialize(deserializer)?;
        let spec = Self {
            version: w.version,
            env: w.env,
            source: w.source,
            topic_namer: w.topic_namer,
            prompt: w.prompt,
        };
        if spec.key() == w.key {
            Ok(spec)
        } else {
            Err(de::Error::custom("key is the hash of the pack's identity"))
        }
    }
}

/// The pack an import is made from, and the topic run the pack was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackSource {
    pub job_id: JobId,
    pub topic_run_job_id: JobId,
    pub conversation_id: PublicId,
    pub report_id: PublicId,
}

/// The narrative import's specification: what the narrative was made from.
/// It is the admission's `p_spec`, and the run-record read gives it to the
/// conversation's moderators, so it holds nothing private: the importing
/// account is not in it, in any field (see [`NarrativeImportReceipt`]). Its
/// key names the pack, the env, the section, the model and the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NarrativeImportSpec {
    pub version: u32,
    pub env: Env,
    pub source: PackSource,
    pub topic_namer: TopicNamer,
    pub prompt: PromptIdentity,
    pub export_id: ExportId,
    pub input_digest: Sha256Hex,
    pub section: Option<SectionName>,
    /// The model as its user named it: data, never a closed list.
    pub model: Label,
    pub document_sha256: Sha256Hex,
    /// The SHA-256 of the exact prompt text, when the importer states it.
    pub prompt_sha256: Option<Sha256Hex>,
    /// Who ran the model, as they want it shown, when stated.
    pub runner: Option<Label>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportWire {
    schema: SpecSchema,
    key: Sha256Hex,
    operation: ImportOperation,
    version: u32,
    env: Env,
    source: PackSource,
    topic_namer: TopicNamer,
    prompt: PromptIdentity,
    export_id: ExportId,
    input_digest: Sha256Hex,
    #[serde(deserialize_with = "required")]
    section: Option<SectionName>,
    model: Label,
    document_sha256: Sha256Hex,
    #[serde(deserialize_with = "required")]
    prompt_sha256: Option<Sha256Hex>,
    #[serde(deserialize_with = "required")]
    runner: Option<Label>,
}

impl NarrativeImportSpec {
    /// The specification of `import` over the pack `pack_job_id` made by
    /// `pack`. Refused when the import names another conversation or report.
    /// (Whether `export_id` and `input_digest` are the sealed pack's is
    /// checked against the pack's stored output, before admission.)
    pub fn new(
        env: Env,
        pack_job_id: JobId,
        pack: &PromptPackSpec,
        import: &NarrativeImport,
        prompt_sha256: Option<Sha256Hex>,
        runner: Option<Label>,
    ) -> Result<Self, Refusal> {
        if import.conversation_id != pack.source.conversation_id
            || import.report_id != pack.source.report_id
        {
            return Err(Refusal::new(
                RefusalCode::InvalidNarrative,
                "The import names another conversation or report than its inputs.",
            ));
        }
        Ok(Self {
            version: IMPORT_VERSION,
            env,
            source: PackSource {
                job_id: pack_job_id,
                topic_run_job_id: pack.source.job_id.clone(),
                conversation_id: pack.source.conversation_id.clone(),
                report_id: pack.source.report_id.clone(),
            },
            topic_namer: pack.topic_namer.clone(),
            prompt: pack.prompt.clone(),
            export_id: import.export_id.clone(),
            input_digest: import.input_digest.clone(),
            section: import.section.clone(),
            model: import.model.clone(),
            document_sha256: import.document_sha256(),
            prompt_sha256,
            runner,
        })
    }
    /// The canonical object whose SHA-256 is the key.
    pub fn key_object(&self) -> String {
        format!(
            "{{\"document_sha256\":{},\"env\":{},\"model\":{},\"operation\":{},\"schema\":{},\"section\":{},\"source_job_id\":{},\"version\":{}}}",
            quoted(self.document_sha256.as_str()),
            quoted(self.env.as_str()),
            quoted(self.model.as_str()),
            quoted(IMPORT_OPERATION),
            quoted(KEY_SCHEMA),
            self.section
                .as_ref()
                .map_or_else(|| "null".to_owned(), |s| quoted(s.as_str())),
            quoted(self.source.job_id.as_str()),
            self.version
        )
    }
    pub fn key(&self) -> Sha256Hex {
        Sha256Hex::new(sha256_hex(self.key_object().as_bytes())).expect("a SHA-256 is hex")
    }
    fn wire(&self) -> ImportWire {
        ImportWire {
            schema: SpecSchema,
            key: self.key(),
            operation: ImportOperation,
            version: self.version,
            env: self.env.clone(),
            source: self.source.clone(),
            topic_namer: self.topic_namer.clone(),
            prompt: self.prompt.clone(),
            export_id: self.export_id.clone(),
            input_digest: self.input_digest.clone(),
            section: self.section.clone(),
            model: self.model.clone(),
            document_sha256: self.document_sha256.clone(),
            prompt_sha256: self.prompt_sha256.clone(),
            runner: self.runner.clone(),
        }
    }
    fn from_wire(w: ImportWire) -> Result<Self, Invalid> {
        let spec = Self {
            version: w.version,
            env: w.env,
            source: w.source,
            topic_namer: w.topic_namer,
            prompt: w.prompt,
            export_id: w.export_id,
            input_digest: w.input_digest,
            section: w.section,
            model: w.model,
            document_sha256: w.document_sha256,
            prompt_sha256: w.prompt_sha256,
            runner: w.runner,
        };
        if spec.key() == w.key {
            Ok(spec)
        } else {
            Err(Invalid(
                "key is the hash of the import's identity".to_owned(),
            ))
        }
    }
}
impl Serialize for NarrativeImportSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.wire().serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for NarrativeImportSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::from_wire(ImportWire::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

/// The account that imported a narrative (`users.uid`, a positive int4).
/// Private: no `Serialize`, and `Debug` does not print it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ImportingAccount(NonZeroU32);
impl ImportingAccount {
    pub fn new(uid: i64) -> Option<Self> {
        u32::try_from(uid)
            .ok()
            .filter(|uid| i64::from(*uid) <= i64::from(i32::MAX))
            .and_then(NonZeroU32::new)
            .map(Self)
    }
    pub fn uid(self) -> u32 {
        self.0.get()
    }
}
impl fmt::Debug for ImportingAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ImportingAccount(<private>)")
    }
}

/// The private receipt of a narrative import: the account that imported the
/// narrative whose specification has this key. It is kept apart from the
/// specification, as the collective exchange keeps its importer in a private
/// receipt: the specification is the admission's `p_spec`, which
/// `pd_derived_admit` (migration 000050) keeps as the run's
/// `config_effective.derived`, and the run-record read gives
/// `config_effective` to the conversation's moderators. This type has no
/// `Serialize` and its `Debug` does not print the account, so no public
/// path can write it. Where it is stored is decided with the schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NarrativeImportReceipt {
    import_key: Sha256Hex,
    account: ImportingAccount,
}
impl NarrativeImportReceipt {
    /// The receipt of `spec`, imported by `account`.
    pub fn new(spec: &NarrativeImportSpec, account: ImportingAccount) -> Self {
        Self {
            import_key: spec.key(),
            account,
        }
    }
    /// A receipt read back from where it is stored.
    pub fn from_parts(import_key: Sha256Hex, account: ImportingAccount) -> Self {
        Self {
            import_key,
            account,
        }
    }
    /// The key of the import's specification (and of its job).
    pub fn import_key(&self) -> &Sha256Hex {
        &self.import_key
    }
    pub fn account(&self) -> ImportingAccount {
        self.account
    }
    /// An import whose specification the admission already holds: the
    /// account that imported it is answered with the existing job; another
    /// account is refused with [`RefusalCode::AlreadyImported`] (409).
    pub fn check_importer(&self, account: ImportingAccount) -> Result<(), Refusal> {
        if account == self.account {
            Ok(())
        } else {
            Err(Refusal::already_imported())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const CASES: &str =
        include_str!("../../../server/__tests__/fixtures/narrative-import/cases.json");
    const SCHEMA: &str =
        include_str!("../../../server/__tests__/fixtures/narrative-import/schema.json");

    pub(crate) fn cases() -> Value {
        serde_json::from_str(CASES).expect("cases.json")
    }

    /// The fixtures' two value forms, `$repeat` and `$fill`.
    fn expand(value: &Value) -> Value {
        match value {
            Value::Object(m) if m.contains_key("$repeat") => {
                let times = m["times"].as_u64().unwrap() as usize;
                Value::from(m["$repeat"].as_str().unwrap().repeat(times))
            }
            Value::Object(m) if m.contains_key("$fill") => {
                let times = m["times"].as_u64().unwrap() as usize;
                Value::Array(vec![expand(&m["$fill"]); times])
            }
            Value::Object(m) => {
                Value::Object(m.iter().map(|(k, v)| (k.clone(), expand(v))).collect())
            }
            Value::Array(a) => Value::Array(a.iter().map(expand).collect()),
            other => other.clone(),
        }
    }

    fn at<'a>(mut value: &'a mut Value, path: &[Value]) -> &'a mut Value {
        for step in path {
            value = match step {
                Value::String(k) => &mut value[k.as_str()],
                Value::Number(i) => {
                    let i = i.as_u64().unwrap() as usize;
                    let items = value.as_array_mut().unwrap();
                    if items.len() == i {
                        items.push(Value::Null);
                    }
                    &mut items[i]
                }
                other => panic!("bad path step {other}"),
            };
        }
        value
    }

    /// A case's body as the bytes a client would send.
    pub(crate) fn body(case: &Value, base: &Value) -> Vec<u8> {
        if let Some(raw) = case.get("raw") {
            return raw.as_str().unwrap().as_bytes().to_vec();
        }
        let mut body = case.get("body").map_or_else(|| expand(base), expand);
        for pair in case
            .get("set")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            *at(&mut body, pair[0].as_array().unwrap()) = expand(&pair[1]);
        }
        if let Some(path) = case.get("delete").and_then(Value::as_array) {
            let (last, parent) = path.split_last().unwrap();
            at(&mut body, parent)
                .as_object_mut()
                .unwrap()
                .remove(last.as_str().unwrap())
                .expect("the deleted key exists");
        }
        serde_json::to_vec(&body).unwrap()
    }

    pub(crate) fn named<'a>(
        c: &'a Value,
        list: &str,
    ) -> impl Iterator<Item = (&'a str, &'a Value)> {
        c[list]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| (case["name"].as_str().unwrap(), case))
    }

    #[test]
    fn the_shared_bodies_are_accepted_and_refused_as_node_does() {
        let c = cases();
        let mut counted = (0, 0);
        for (name, case) in named(&c, "accepted") {
            if let Err(e) = NarrativeImport::decode(&body(case, &c["base"])) {
                panic!("{name}: refused: {e:?}");
            }
            counted.0 += 1;
        }
        for (name, case) in named(&c, "refused").chain(named(&c, "rust_stricter")) {
            assert!(
                NarrativeImport::decode(&body(case, &c["base"])).is_err(),
                "{name}: accepted"
            );
            counted.1 += 1;
        }
        assert_eq!(counted, (24, 89));
    }

    #[test]
    fn decoding_bounds_the_raw_body_then_the_compact_json() {
        let c = cases();
        let base = body(&json!({}), &c["base"]);
        let mut padded = base.clone();
        padded.extend(std::iter::repeat_n(b' ', MAX_IMPORT_BYTES + 1 - base.len()));
        let raw = NarrativeImport::decode(&padded).unwrap_err();
        assert_eq!(
            (raw.status(), raw.code.code()),
            (413, "NARRATIVE_TOO_LARGE")
        );
        let shape = NarrativeImport::decode(b"{}").unwrap_err();
        assert_eq!(
            (shape.status(), shape.code.code()),
            (422, "INVALID_NARRATIVE")
        );
        assert_eq!(
            NarrativeImport::decode(&base)
                .unwrap()
                .section
                .as_ref()
                .map(SectionName::as_str),
            Some("group_informed_consensus")
        );
    }

    #[test]
    fn results_are_checked_against_the_exported_sections_as_node_does() {
        let c = cases();
        for (name, case) in named(&c, "results_checks") {
            let import = NarrativeImport::decode(&body(case, &c["base"])).unwrap();
            let exported: Vec<ExportedSection> = case["exported"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| ExportedSection {
                    section: SectionName::new(s["section"].as_str().unwrap()).unwrap(),
                    citation_ids: serde_json::from_value(s["citation_ids"].clone()).unwrap(),
                })
                .collect();
            let verdict = match import.check_results(&exported) {
                Ok(()) => "accepted",
                Err(e) => {
                    assert_eq!(e.status(), 422, "{name}");
                    "refused"
                }
            };
            assert_eq!(verdict, case["verdict"], "{name}");
        }
    }

    #[test]
    fn the_document_digest_is_nodes_canonical_digest() {
        let c = cases();
        for (name, case) in named(&c, "digest_cases") {
            let canonical = canonical_json(&case["value"]);
            assert_eq!(sha256_hex(canonical.as_bytes()), case["sha256"], "{name}");
        }
        let import = NarrativeImport::decode(&body(&json!({}), &c["base"])).unwrap();
        assert_eq!(
            import.document_sha256().as_str(),
            c["digest_cases"][0]["sha256"]
        );
    }

    #[test]
    fn the_served_schema_is_nodes_schema() {
        let committed: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(import_schema(), committed);
        assert_eq!(committed["title"], IMPORT_SCHEMA_TITLE);
        assert_eq!(
            committed["properties"]["results"]["maxItems"],
            json!(MAX_SECTIONS)
        );
        assert_eq!(serde_json::to_value(ResultSchema).unwrap(), committed);
        assert!(serde_json::from_value::<ResultSchema>(json!({})).is_err());
    }

    #[test]
    fn an_imported_document_becomes_the_stored_document_unchanged() {
        let c = cases();
        let import = NarrativeImport::decode(&body(&json!({}), &c["base"])).unwrap();
        let document = &import.results.as_slice()[0].report_data;
        assert_eq!(
            serde_json::to_value(document.to_document()).unwrap(),
            serde_json::to_value(document).unwrap()
        );
        assert_eq!(
            serde_json::to_value(document).unwrap(),
            c["base"]["results"][0]["report_data"]
        );
    }

    fn inputs() -> NarrativeInputs {
        serde_json::from_value(json!({
            "schema_version": 1,
            "conversation_id": "demo",
            "report_id": "rdemo",
            "export_id": "external_00000000-0000-4000-8000-000000000000",
            "input_digest": "ab".repeat(32),
            "pack_job_id": "00000000-0000-4000-8000-0000000000aa",
            "topic_namer": {"kind": "keywords"},
            "vote_convention": export_vote_convention(),
            "result_schema": import_schema(),
            "sections": [{
                "section": "group_informed_consensus",
                "request": {"system": "<system/>", "messages": [{"role": "user", "content": "prompt"}], "max_tokens": 8000},
                "comments_xml": "<comments/>",
                "comments_csv": "comment_id,comment\n",
                "citation_ids": [1, 2],
            }],
        }))
        .unwrap()
    }

    /// polis-cli's `has_error` (polis-client/src/lib.rs): a body it reads as
    /// an error.
    fn cli_reads_as_error(v: &Value) -> bool {
        v.get("ok") == Some(&Value::Bool(false))
            || v.get("success") == Some(&Value::Bool(false))
            || v.get("error")
                .is_some_and(|x| !x.is_null() && x != false && x != "")
            || v.get("status")
                .and_then(Value::as_str)
                .is_some_and(|x| x == "error" || x == "failed")
            || v.as_str().is_some_and(|x| x.starts_with("polis_err_"))
    }

    #[test]
    fn the_inputs_answer_is_what_the_cli_reads() {
        let v = serde_json::to_value(inputs()).unwrap();
        // narrative.rs: the checks before it writes anything, then each file.
        let sections = v["sections"].as_array().unwrap();
        assert!((1..=99).contains(&sections.len()));
        assert_eq!(
            (v["conversation_id"].as_str(), v["report_id"].as_str()),
            (Some("demo"), Some("rdemo"))
        );
        assert!(v["result_schema"].is_object());
        for s in sections {
            for text in [
                &s["request"]["system"],
                &s["request"]["messages"][0]["content"],
                &s["comments_xml"],
                &s["comments_csv"],
            ] {
                assert!(text.is_string());
            }
        }
        assert!(v["export_id"].is_string() && v["input_digest"].is_string());
        assert!(!cli_reads_as_error(&v));
        assert_eq!(
            serde_json::from_value::<NarrativeInputs>(v).unwrap(),
            inputs()
        );
    }

    #[test]
    fn the_inputs_declare_the_export_vote_convention_and_nothing_else() {
        let v = serde_json::to_value(inputs()).unwrap();
        assert_eq!(
            votes::declaration(votes::SOURCE_AGREE_EXPORT).unwrap(),
            format!(
                "{DECLARATION_PREFIX}{}",
                v["vote_convention"].as_str().unwrap()
            )
        );
        let wire = votes::WIRE_DECLARATION
            .strip_prefix(DECLARATION_PREFIX)
            .unwrap();
        assert_ne!(wire, export_vote_convention());
        for other in [
            json!(wire),
            json!(votes::EXPORT_DECLARATION),
            json!(""),
            json!(null),
        ] {
            let mut changed = v.clone();
            changed["vote_convention"] = other.clone();
            assert!(
                serde_json::from_value::<NarrativeInputs>(changed).is_err(),
                "{other}"
            );
        }
    }

    #[test]
    fn the_inputs_answer_refuses_what_the_cli_cannot_take_or_must_not_see() {
        let v = serde_json::to_value(inputs()).unwrap();
        let refused = |edit: &dyn Fn(&mut Value)| {
            let mut changed = v.clone();
            edit(&mut changed);
            serde_json::from_value::<NarrativeInputs>(changed).is_err()
        };
        assert!(refused(&|v| v["sections"] = json!([])));
        assert!(refused(&|v| {
            let one = v["sections"][0].clone();
            v["sections"] = Value::Array(vec![one; 100]);
        }));
        // The pack step's internal metadata (it holds the internal conversation id).
        assert!(refused(
            &|v| v["sections"][0]["request"]["metadata"] = json!({"conversation_id": 7})
        ));
        assert!(refused(
            &|v| v["sections"][0]["request"]["model"] = json!("a model")
        ));
        assert!(refused(
            &|v| v["sections"][0]["request"]["messages"][0]["role"] = json!("assistant")
        ));
        assert!(refused(&|v| v["sections"][0]["section"] = json!("job#0#1")));
        assert!(refused(&|v| v["status"] = json!("success")));
        assert!(refused(&|v| v["conversation_id"] = json!(7)));
        let mut many = v.clone();
        let one = many["sections"][0].clone();
        many["sections"] = Value::Array(vec![one; 99]);
        assert!(serde_json::from_value::<NarrativeInputs>(many).is_ok());
    }

    #[test]
    fn inputs_sizes_choose_between_serving_and_naming_a_section() {
        let mib = 1024 * 1024;
        assert!(check_inputs_size(&[mib; 6], false).is_ok());
        assert!(check_inputs_size(&[1; 99], false).is_ok());
        let whole = check_inputs_size(&[mib, 5 * mib + 1], false).unwrap_err();
        assert_eq!(
            (whole.status(), whole.code.code()),
            (422, "NARRATIVE_INPUTS_TOO_LARGE")
        );
        assert!(whole.message.contains("--section"));
        assert_eq!(
            check_inputs_size(&[1; 100], false).unwrap_err().code,
            RefusalCode::InputsTooLarge
        );
        assert!(check_inputs_size(&[6 * mib], true).is_ok());
        let one = check_inputs_size(&[6 * mib + 1], true).unwrap_err();
        assert_eq!(
            (one.status(), one.code.code()),
            (422, "NARRATIVE_SECTION_TOO_LARGE")
        );
    }

    #[test]
    fn the_import_reply_is_a_job_and_its_state_and_never_reads_as_an_error() {
        for state in ["queued", "running", "succeeded", "dead", "cancelled"] {
            let reply: ImportReply = serde_json::from_value(
                json!({"job_id": "00000000-0000-4000-8000-0000000000bb", "state": state}),
            )
            .unwrap();
            let v = serde_json::to_value(&reply).unwrap();
            let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
            assert_eq!(keys.len(), 2);
            assert!(v.get("job_id").is_some() && v.get("state").is_some());
            for forbidden in ["status", "error", "ok", "success"] {
                assert!(v.get(forbidden).is_none());
            }
            assert!(!cli_reads_as_error(&v));
            assert_eq!(Admission::Enqueued(reply.clone()).status(), 202);
            assert_eq!(Admission::Existing(reply.clone()).status(), 200);
            assert_eq!(Admission::Existing(reply.clone()).reply(), &reply);
        }
        let with_status = json!({"job_id": "00000000-0000-4000-8000-0000000000bb", "state": "queued", "status": "ok"});
        assert!(serde_json::from_value::<ImportReply>(with_status).is_err());
        let failed = json!({"job_id": "00000000-0000-4000-8000-0000000000bb", "state": "failed"});
        assert!(serde_json::from_value::<ImportReply>(failed).is_err());
    }

    #[test]
    fn no_refusal_is_a_404_and_every_refusal_reads_as_an_error() {
        let mut codes = HashSet::new();
        for code in RefusalCode::ALL {
            assert_ne!(code.status(), 404, "{code:?}");
            assert!(codes.insert(code.code()), "{code:?} repeats a wire code");
            let body = serde_json::to_value(Refusal::new(code, "m")).unwrap();
            assert_eq!(
                body,
                json!({"status": "error", "code": code.code(), "message": "m"})
            );
            assert!(cli_reads_as_error(&body));
        }
        assert_eq!(RefusalCode::ReportNotFound.status(), 422);
        assert_eq!(RefusalCode::SectionNotFound.status(), 422);
        assert_eq!(RefusalCode::StaleInputs.status(), 422);
        assert_eq!(RefusalCode::ImportConflict.status(), 409);
        for word in [
            "source_missing",
            "source_env",
            "source_conversation",
            "source_not_succeeded",
        ] {
            let refusal = Refusal::from_admission_word(word).unwrap();
            assert_eq!(refusal.status(), 422);
            assert!(refusal.message.contains(word));
        }
        assert!(Refusal::from_admission_word("key_conflict").is_none());
    }

    #[test]
    fn the_namer_is_the_runs_model_or_keywords_and_a_run_without_names_has_none() {
        let models = |topic_names: Option<&str>| -> RunModels {
            serde_json::from_value(json!({
                "embedding": null, "cluster": null, "cluster_seed": null,
                "topic_names": topic_names, "narrative": null, "statement": null,
            }))
            .unwrap()
        };
        assert_eq!(
            TopicNamer::from_run(&models(Some("a-naming-model")), true),
            Some(TopicNamer::Model {
                model: ModelName::new("a-naming-model").unwrap()
            })
        );
        assert_eq!(
            TopicNamer::from_run(&models(None), true),
            Some(TopicNamer::Keywords {})
        );
        assert_eq!(TopicNamer::from_run(&models(None), false), None);
        assert_eq!(
            serde_json::to_value(TopicNamer::Keywords {}).unwrap(),
            json!({"kind": "keywords"})
        );
        assert_eq!(
            serde_json::to_value(TopicNamer::Model {
                model: ModelName::new("m").unwrap()
            })
            .unwrap(),
            json!({"kind": "model", "model": "m"})
        );
        assert!(
            serde_json::from_value::<TopicNamer>(json!({"kind": "keywords", "model": "m"}))
                .is_err()
        );
        assert!(serde_json::from_value::<TopicNamer>(json!({"kind": "llm"})).is_err());
    }

    fn pack() -> PromptPackSpec {
        PromptPackSpec {
            version: PACK_VERSION,
            env: Env::new("shadow-delphi-1").unwrap(),
            source: TopicRunSource {
                job_id: JobId::new("00000000-0000-4000-8000-0000000000cc").unwrap(),
                conversation_id: PublicId::new("demo").unwrap(),
                report_id: PublicId::new("rdemo").unwrap(),
            },
            topic_namer: TopicNamer::Keywords {},
            prompt: PromptIdentity {
                version: Label::new("narrative-prompts 1").unwrap(),
                sha256: Sha256Hex::new("cd".repeat(32)).unwrap(),
            },
        }
    }

    #[test]
    fn the_pack_specification_is_named_by_its_key_and_round_trips() {
        let spec = pack();
        let v = serde_json::to_value(&spec).unwrap();
        // pd_derived_admit's own checks: spec.key is the key, spec.source.job_id the source.
        assert_eq!(v["key"], spec.key().as_str());
        assert_eq!(v["source"]["job_id"], spec.source.job_id.as_str());
        assert_eq!(
            (v["schema"].as_str(), v["operation"].as_str()),
            (Some(SPEC_SCHEMA), Some(PACK_OPERATION))
        );
        assert_eq!(v["vote_convention"], export_vote_convention());
        assert_eq!(
            sha256_hex(spec.key_object().as_bytes()),
            spec.key().as_str()
        );
        let object: Value = serde_json::from_str(&spec.key_object()).unwrap();
        assert_eq!(canonical_json(&object), spec.key_object());
        assert_eq!(
            serde_json::from_value::<PromptPackSpec>(v.clone()).unwrap(),
            spec
        );
        let mut tampered = v.clone();
        tampered["key"] = json!("00".repeat(32));
        assert!(serde_json::from_value::<PromptPackSpec>(tampered).is_err());
        let mut extra = v;
        extra["model"] = json!("m");
        assert!(serde_json::from_value::<PromptPackSpec>(extra).is_err());
    }

    #[test]
    fn the_pack_key_changes_with_its_identity_and_not_with_its_namer() {
        let key = pack().key();
        let changed = |edit: &dyn Fn(&mut PromptPackSpec)| {
            let mut spec = pack();
            edit(&mut spec);
            spec.key()
        };
        assert_ne!(changed(&|s| s.version = 2), key);
        assert_ne!(changed(&|s| s.env = Env::new("delphi").unwrap()), key);
        assert_ne!(
            changed(&|s| s.prompt.sha256 = Sha256Hex::new("ef".repeat(32)).unwrap()),
            key
        );
        assert_ne!(
            changed(&|s| s.prompt.version = Label::new("narrative-prompts 2").unwrap()),
            key
        );
        assert_ne!(
            changed(
                &|s| s.source.job_id = JobId::new("00000000-0000-4000-8000-0000000000dd").unwrap()
            ),
            key
        );
        assert_eq!(
            changed(&|s| s.topic_namer = TopicNamer::Model {
                model: ModelName::new("m").unwrap()
            }),
            key
        );
    }

    fn import(model: &str) -> NarrativeImport {
        let c = cases();
        let mut base = c["base"].clone();
        base["model"] = json!(model);
        NarrativeImport::decode(&serde_json::to_vec(&base).unwrap()).unwrap()
    }

    fn import_spec(model: &str) -> NarrativeImportSpec {
        NarrativeImportSpec::new(
            Env::new("shadow-delphi-1").unwrap(),
            JobId::new("00000000-0000-4000-8000-0000000000ee").unwrap(),
            &pack(),
            &import(model),
            None,
            Some(Label::new("polis-cli").unwrap()),
        )
        .unwrap()
    }

    #[test]
    fn the_import_specification_records_the_run_namer_prompt_and_model_as_data() {
        let spec = import_spec("example-model 1.0");
        let v = serde_json::to_value(&spec).unwrap();
        assert_eq!(v["key"], spec.key().as_str());
        assert_eq!(
            v["source"]["job_id"],
            "00000000-0000-4000-8000-0000000000ee"
        );
        assert_eq!(
            v["source"]["topic_run_job_id"],
            pack().source.job_id.as_str()
        );
        assert_eq!(v["topic_namer"], json!({"kind": "keywords"}));
        assert_eq!(
            v["prompt"],
            json!({"version": "narrative-prompts 1", "sha256": "cd".repeat(32)})
        );
        assert_eq!(v["model"], "example-model 1.0");
        assert_eq!(v["document_sha256"], cases()["digest_cases"][0]["sha256"]);
        assert_eq!(
            (v["prompt_sha256"].clone(), v["runner"].clone()),
            (Value::Null, json!("polis-cli"))
        );
        assert_eq!(
            serde_json::from_value::<NarrativeImportSpec>(v).unwrap(),
            spec
        );
        // A model nobody has named before is a value, not a new kind: no list to extend.
        let unseen = import_spec("Some/Future-Model 9.9:preview");
        assert_ne!(unseen.key(), spec.key());
        assert_eq!(
            serde_json::to_value(&unseen).unwrap()["model"],
            "Some/Future-Model 9.9:preview"
        );
        let other_conversation = {
            let mut i = import("m");
            i.conversation_id = PublicId::new("other").unwrap();
            i
        };
        let refused = NarrativeImportSpec::new(
            Env::new("shadow-delphi-1").unwrap(),
            JobId::new("00000000-0000-4000-8000-0000000000ee").unwrap(),
            &pack(),
            &other_conversation,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(
            (refused.status(), refused.code),
            (422, RefusalCode::InvalidNarrative)
        );
    }

    /// Every key and every value in a JSON value, as text.
    fn every_key_and_value(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    out.push(k.clone());
                    every_key_and_value(x, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|x| every_key_and_value(x, out)),
            other => out.push(other.to_string()),
        }
    }

    #[test]
    fn the_serialized_specification_contains_no_account_field_or_value() {
        let spec = import_spec("m");
        let receipt = NarrativeImportReceipt::new(&spec, ImportingAccount::new(4242).unwrap());
        let value = serde_json::to_value(&spec).unwrap();
        let mut seen = Vec::new();
        every_key_and_value(&value, &mut seen);
        for item in &seen {
            let item = item.to_ascii_lowercase();
            assert!(
                !item.contains("account")
                    && !item.contains("uid")
                    && !item.contains("imported_by")
                    && !item.contains("4242"),
                "{item}"
            );
        }
        let text = serde_json::to_string(&spec).unwrap();
        assert!(
            !text.contains("account") && !text.contains("4242"),
            "{text}"
        );
        // The specification is the whole of what the admission stores; it
        // reads back to itself, and one carrying an account is refused.
        assert_eq!(
            serde_json::from_value::<NarrativeImportSpec>(value.clone()).unwrap(),
            spec
        );
        let mut with_account = value;
        with_account["account"] = json!({"uid": 4242});
        assert!(serde_json::from_value::<NarrativeImportSpec>(with_account).is_err());
        // The receipt holds the account and never prints it.
        assert_eq!(receipt.account().uid(), 4242);
        assert_eq!(receipt.import_key(), &spec.key());
        let debug = format!("{receipt:?}");
        assert!(!debug.contains("4242"), "{debug}");
        for uid in [0, -1, i64::from(i32::MAX) + 1] {
            assert!(ImportingAccount::new(uid).is_none());
        }
        assert!(ImportingAccount::new(i64::from(i32::MAX)).is_some());
    }

    #[test]
    fn the_import_key_names_pack_section_model_and_document_and_not_the_account() {
        let spec = import_spec("m");
        let first = NarrativeImportReceipt::new(&spec, ImportingAccount::new(1).unwrap());
        let second = NarrativeImportReceipt::new(&spec, ImportingAccount::new(2).unwrap());
        assert_eq!(first.import_key(), second.import_key());
        assert_eq!(
            NarrativeImportReceipt::from_parts(spec.key(), ImportingAccount::new(1).unwrap()),
            first
        );
        // The same account again is the existing job; another account is
        // told that this exact narrative is already imported.
        assert!(first
            .check_importer(ImportingAccount::new(1).unwrap())
            .is_ok());
        let refused = first
            .check_importer(ImportingAccount::new(2).unwrap())
            .unwrap_err();
        assert_eq!(
            (refused.status(), refused.code),
            (409, RefusalCode::AlreadyImported)
        );
        assert!(refused.message.contains("already imported"));
        assert_ne!(import_spec("n").key(), spec.key());
        let mut whole = spec.clone();
        whole.section = None;
        assert_ne!(whole.key(), spec.key());
        assert!(whole.key_object().contains("\"section\":null"));
        let object: Value = serde_json::from_str(&spec.key_object()).unwrap();
        assert_eq!(canonical_json(&object), spec.key_object());
    }

    /// The CLI (polis-client) replaces a refusal with its own guidance when
    /// [`crate::upstream::code_from`] finds a code it knows in the body, and
    /// otherwise answers by status and prints the server's code and message.
    #[test]
    fn the_cli_reads_each_refusal_code_as_meant() {
        let known_to_cli = [
            (RefusalCode::AuthRequired, "auth_required"),
            (RefusalCode::OwnerRequired, "owner_required"),
            (RefusalCode::SectionNotFound, "section_not_found"),
            (RefusalCode::InvalidNarrative, "invalid_narrative"),
            (RefusalCode::StaleInputs, "stale_narrative_inputs"),
            (RefusalCode::ImportConflict, "narrative_conflict"),
            (
                RefusalCode::InputsUnavailable,
                "narrative_inputs_unavailable",
            ),
            (
                RefusalCode::StorageUnavailable,
                "narrative_storage_unavailable",
            ),
        ];
        for code in RefusalCode::ALL {
            let body = serde_json::to_value(Refusal::new(code, "m")).unwrap();
            let found = crate::upstream::code_from(&body);
            match known_to_cli.iter().find(|(c, _)| *c == code) {
                Some((_, kind)) => {
                    assert_eq!(found, Some(code.code()), "{code:?}");
                    assert_eq!(crate::upstream::guidance(code.code()).code, *kind);
                }
                None => assert_eq!(found, None, "{code:?}"),
            }
        }
        // The two refusals whose meaning the CLI has no guidance for keep
        // their own message: neither the code nor the message is one it knows.
        for refusal in [Refusal::permission_required(), Refusal::already_imported()] {
            let body = serde_json::to_value(&refusal).unwrap();
            assert_eq!(crate::upstream::code_from(&body), None, "{body}");
        }
        assert_eq!(RefusalCode::PermissionRequired.status(), 403);
        assert_eq!(RefusalCode::OwnerRequired.status(), 403);
        assert_eq!(RefusalCode::AlreadyImported.status(), 409);
        assert_eq!(RefusalCode::InputsUnavailable.status(), 503);
        assert_eq!(RefusalCode::StorageUnavailable.status(), 503);
    }
}
