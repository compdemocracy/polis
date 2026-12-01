//! The check step of a narrative import: one imported narrative held
//! against the prompt pack it was written from, answered sealed or failed
//! with a closed reason ([`check_narrative`]).
//!
//! What it checks, and nothing else:
//!
//! - the bytes are the import body, "External agent narrative import v1",
//!   decoded exactly as the import route decodes it ([`NarrativeImport`]),
//!   within 1 MiB raw and compact;
//! - the document limits Node's schema states
//!   (server/src/routes/delphi/narrativeResultSchema.ts), each with a reason
//!   of its own: 1 to 99 results; per document 1 to 20 paragraphs; per
//!   paragraph 1 to 30 sentences; per sentence 1 to 30 clauses; per clause
//!   0 to 100 citations; ids 1 to 100, titles 1 to 500 and clause text 1 to
//!   4000 UTF-16 code units (JavaScript's `length`); and one result's
//!   compact JSON at most 250,000 bytes (Node's storage limit in
//!   `validateResults`);
//! - every object is a JSON object: an array in its place is refused, as
//!   Node's schema refuses it;
//! - the sections exported are the ones the job's record says were
//!   ([`Exported`], supplied by the caller from the pack job and its export,
//!   never read from the import); the import's own `section` says the same
//!   (the one section exported, or `null` for the whole pack), and each
//!   result's section is in the pack and was exported, once each, covering
//!   exactly what was exported;
//! - every citation is a comment id in its own section's pack entry.
//!
//! It does not judge the narrative, compare digests or identities (binding
//! the import to its export through `export_id` and `input_digest` is the
//! caller's, before it calls this), read or write anything, or
//! keep any state between calls: it is a pure function of its two
//! arguments. Nothing calls it yet; the derived worker's dispatch will.
//!
//! Bounds. With `n` the import's bytes and `P` the comment ids of the pack
//! sections the import names: time is O(n + P + S) and memory O(n + P + S),
//! `S` the pack's sections (each named section's ids go into one hash set,
//! dropped before the next). The raw bytes are refused past
//! [`MAX_IMPORT_BYTES`] before anything is parsed, so `n` is at most 1 MiB,
//! and serde_json's recursion limit (128) bounds nesting, so no input can
//! exhaust the stack. The body is parsed twice (loosely, to name the limit
//! it breaks; then to the import type) and serialized once more to measure
//! its compact size. Measured on a 1 MiB import: tests/narrative_check_bounds.rs.
use crate::delphi_job_result::Tid;
use crate::delphi_narrative_exchange::object_only;
use crate::delphi_narrative_exchange::{
    compact_bytes, js_length, ExportedSection, NarrativeImport, SectionName, MAX_IMPORT_BYTES,
    MAX_RESULT_BYTES, MAX_SECTIONS,
};
use serde::de::IgnoredAny;
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;

/// Paragraphs in one document.
pub const MAX_PARAGRAPHS: usize = 20;
/// Sentences in one paragraph.
pub const MAX_SENTENCES: usize = 30;
/// Clauses in one sentence.
pub const MAX_CLAUSES: usize = 30;
/// Citations in one clause.
pub const MAX_CITATIONS: usize = 100;
/// A document's or paragraph's id, in UTF-16 code units.
pub const MAX_ID_UNITS: usize = 100;
/// A document's or paragraph's title, in UTF-16 code units.
pub const MAX_TITLE_UNITS: usize = 500;
/// A clause's text, in UTF-16 code units.
pub const MAX_CLAUSE_UNITS: usize = 4000;

/// Why a narrative failed its check. Closed: a new reason is a new variant
/// and a new word, never free text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FailReason {
    /// The raw bytes, or the import's compact JSON, are over 1 MiB.
    ImportTooLarge,
    /// Not JSON, or not the import schema: a field missing, unknown or of
    /// the wrong type, a pattern not met, a citation that is not an integer
    /// from 0 to 2147483647, nesting past the parser's limit.
    NotTheImportSchema,
    /// No results, or more than 99.
    ResultCount,
    /// A document with no paragraphs, or more than 20.
    ParagraphCount,
    /// A paragraph with no sentences, or more than 30.
    SentenceCount,
    /// A sentence with no clauses, or more than 30.
    ClauseCount,
    /// A clause with more than 100 citations.
    CitationCount,
    /// An id, title or clause text that is empty or past its length.
    TextLength,
    /// One result's compact JSON over 250,000 bytes.
    ResultTooLarge,
    /// The stored pack has no sections, or names one twice: the pack, not
    /// the import, is wrong.
    PackInvalid,
    /// A section the import names is not in the pack.
    UnknownSection,
    /// A result for a section of the pack that this export did not include
    /// (the import exported one section, and this is another).
    SectionNotExported,
    /// Two results for one section.
    DuplicateSection,
    /// An exported section with no result.
    SectionsMissing,
    /// A citation that is not a comment id of its section's pack entry.
    CitationOutsidePack,
}
impl FailReason {
    pub const ALL: [Self; 15] = [
        Self::ImportTooLarge,
        Self::NotTheImportSchema,
        Self::ResultCount,
        Self::ParagraphCount,
        Self::SentenceCount,
        Self::ClauseCount,
        Self::CitationCount,
        Self::TextLength,
        Self::ResultTooLarge,
        Self::PackInvalid,
        Self::UnknownSection,
        Self::SectionNotExported,
        Self::DuplicateSection,
        Self::SectionsMissing,
        Self::CitationOutsidePack,
    ];
    /// The reason's word, as a job's failure records it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImportTooLarge => "import_too_large",
            Self::NotTheImportSchema => "not_the_import_schema",
            Self::ResultCount => "result_count",
            Self::ParagraphCount => "paragraph_count",
            Self::SentenceCount => "sentence_count",
            Self::ClauseCount => "clause_count",
            Self::CitationCount => "citation_count",
            Self::TextLength => "text_length",
            Self::ResultTooLarge => "result_too_large",
            Self::PackInvalid => "pack_invalid",
            Self::UnknownSection => "unknown_section",
            Self::SectionNotExported => "section_not_exported",
            Self::DuplicateSection => "duplicate_section",
            Self::SectionsMissing => "sections_missing",
            Self::CitationOutsidePack => "citation_outside_pack",
        }
    }
}
impl fmt::Display for FailReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The longest [`Failure::detail`], in characters.
pub const MAX_DETAIL_CHARS: usize = 300;

/// A failed check: its reason, and where it was found, for the job's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub reason: FailReason,
    /// Where, as a JSON path (`results[2].report_data.paragraphs[0]`), and
    /// what; at most [`MAX_DETAIL_CHARS`] characters. Escaped as Rust's
    /// `escape_debug` escapes (`\n`, `\u{1b}`, `\"`): a key or value
    /// from the import, which a parse error may quote, can put no control
    /// character, newline or terminal escape into a log.
    pub detail: String,
}
impl Failure {
    fn new(reason: FailReason, detail: impl Into<String>) -> Self {
        let mut detail: String = detail.into().escape_debug().to_string();
        if let Some((cut, _)) = detail.char_indices().nth(MAX_DETAIL_CHARS) {
            detail.truncate(cut);
        }
        Self { reason, detail }
    }
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.reason, self.detail)
    }
}

/// The answer of the check: the import, decoded and held to its pack, or
/// why not.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    Sealed(NarrativeImport),
    Failed(Failure),
}
impl Verdict {
    /// The reason, when it failed.
    pub fn reason(&self) -> Option<FailReason> {
        match self {
            Self::Sealed(_) => None,
            Self::Failed(f) => Some(f.reason),
        }
    }
}

/// What the export an import answers included, as the job's record states
/// it: the caller reads it from the pack job and its export, never from the
/// import being checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exported<'a> {
    /// Every section of the pack (the import's `section` is `null`).
    WholePack,
    /// The one section named (the import's `section` is this name).
    Section(&'a SectionName),
}

/// Checks one imported narrative, its body as the import route received it,
/// against the stored prompt pack it was exported from (every section of the
/// pack, with the comment ids each may cite) and what that export included,
/// from the job's record. The import's own `section` must say the same as
/// `exported`; it never widens or narrows what is held to.
///
/// The caller has already bound the import to its export (its `export_id`
/// and `input_digest` are the export's); this check does not compare them.
///
/// The first failure found wins, in this order: the pack and the record; the
/// raw size; the loose shape; the document limits, in document order; the
/// import type; the compact size; the import's own section; then each result
/// in order (its section, a repeat, its citations, its size); then exported
/// sections left without a result.
pub fn check_narrative(import: &[u8], pack: &[ExportedSection], exported: Exported<'_>) -> Verdict {
    match check(import, pack, exported) {
        Ok(import) => Verdict::Sealed(import),
        Err(failure) => Verdict::Failed(failure),
    }
}

fn check(
    body: &[u8],
    pack: &[ExportedSection],
    record: Exported<'_>,
) -> Result<NarrativeImport, Failure> {
    use FailReason as R;
    if pack.is_empty() {
        return Err(Failure::new(R::PackInvalid, "the pack has no sections"));
    }
    let mut by_name: HashMap<&str, &ExportedSection> = HashMap::with_capacity(pack.len());
    for section in pack {
        if by_name.insert(section.section.as_str(), section).is_some() {
            return Err(Failure::new(
                R::PackInvalid,
                format!("the pack names section {} twice", section.section.as_str()),
            ));
        }
    }
    if let Exported::Section(name) = record {
        if !by_name.contains_key(name.as_str()) {
            return Err(Failure::new(
                R::PackInvalid,
                format!(
                    "the record exported section {}, which is not in the pack",
                    name.as_str()
                ),
            ));
        }
    }
    if body.len() > MAX_IMPORT_BYTES {
        return Err(Failure::new(
            R::ImportTooLarge,
            format!("{} bytes, at most {MAX_IMPORT_BYTES}", body.len()),
        ));
    }
    let loose: LooseImport = serde_json::from_slice(body)
        .map_err(|e| Failure::new(R::NotTheImportSchema, e.to_string()))?;
    loose.limits()?;
    drop(loose);
    let import: NarrativeImport = serde_json::from_slice(body)
        .map_err(|e| Failure::new(R::NotTheImportSchema, e.to_string()))?;
    let compact = compact_bytes(&import);
    if compact > MAX_IMPORT_BYTES {
        return Err(Failure::new(
            R::ImportTooLarge,
            format!("{compact} bytes as compact JSON, at most {MAX_IMPORT_BYTES}"),
        ));
    }

    match (&import.section, record) {
        (Some(name), _) if !by_name.contains_key(name.as_str()) => {
            return Err(Failure::new(
                R::UnknownSection,
                format!("section {} is not in the pack", name.as_str()),
            ));
        }
        (None, Exported::WholePack) => {}
        (Some(name), Exported::Section(exported)) if name == exported => {}
        (said, record) => {
            let words = |s: Option<&SectionName>| {
                s.map_or("the whole pack".to_owned(), |n| {
                    format!("section {}", n.as_str())
                })
            };
            let recorded = match record {
                Exported::WholePack => None,
                Exported::Section(name) => Some(name),
            };
            return Err(Failure::new(
                R::SectionNotExported,
                format!(
                    "the import answers {}; the export was {}",
                    words(said.as_ref()),
                    words(recorded)
                ),
            ));
        }
    }
    let exported: HashSet<&str> = match record {
        Exported::Section(name) => HashSet::from([name.as_str()]),
        Exported::WholePack => by_name.keys().copied().collect(),
    };
    let mut seen: HashSet<&str> = HashSet::with_capacity(exported.len());
    for (i, result) in import.results.as_slice().iter().enumerate() {
        let name = result.section.as_str();
        let Some(section) = by_name.get(name) else {
            return Err(Failure::new(
                R::UnknownSection,
                format!("results[{i}].section {name} is not in the pack"),
            ));
        };
        if !exported.contains(name) {
            return Err(Failure::new(
                R::SectionNotExported,
                format!("results[{i}].section {name} was not exported"),
            ));
        }
        if !seen.insert(name) {
            return Err(Failure::new(
                R::DuplicateSection,
                format!("results[{i}].section {name} already has a result"),
            ));
        }
        let allowed: HashSet<Tid> = section.citation_ids.iter().copied().collect();
        for (p, paragraph) in result.report_data.paragraphs.as_slice().iter().enumerate() {
            for (s, sentence) in paragraph.sentences.as_slice().iter().enumerate() {
                for (c, clause) in sentence.clauses.as_slice().iter().enumerate() {
                    let outside = clause
                        .citations
                        .as_slice()
                        .iter()
                        .find(|id| !allowed.contains(&id.tid()));
                    if let Some(id) = outside {
                        return Err(Failure::new(
                            R::CitationOutsidePack,
                            format!(
                                "results[{i}].report_data.paragraphs[{p}].sentences[{s}].clauses[{c}]: comment {} is not in section {name} of the pack",
                                id.tid().get()
                            ),
                        ));
                    }
                }
            }
        }
        let bytes = compact_bytes(result);
        if bytes > MAX_RESULT_BYTES {
            return Err(Failure::new(
                R::ResultTooLarge,
                format!(
                    "results[{i}] is {bytes} bytes as compact JSON, at most {MAX_RESULT_BYTES}"
                ),
            ));
        }
    }
    if seen.len() != exported.len() {
        let mut missing: Vec<&str> = exported.difference(&seen).copied().collect();
        missing.sort_unstable();
        return Err(Failure::new(
            R::SectionsMissing,
            format!(
                "{} exported section(s) without a result: {}",
                missing.len(),
                missing.join(", ")
            ),
        ));
    }
    Ok(import)
}

// --- the loose shape: only what the limits need, every length unbounded -------
//
// Fields not named here are skipped (the import type refuses unknown ones
// next); text borrows from the body when it holds no escape. Each level is
// read from a JSON object only (`object_only!`), as the import type reads
// it: an array in an object's place fails here, first.

#[derive(Deserialize)]
#[serde(remote = "Self")]
struct LooseImport<'a> {
    #[serde(borrow)]
    results: Vec<LooseResult<'a>>,
}
object_only!(LooseImport<'a> => LooseImport, "an object (the import)");

#[derive(Deserialize)]
#[serde(remote = "Self")]
struct LooseResult<'a> {
    #[serde(borrow)]
    report_data: LooseDocument<'a>,
}
object_only!(LooseResult<'a> => LooseResult, "an object (a result)");

#[derive(Deserialize)]
#[serde(remote = "Self")]
struct LooseDocument<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    title: Cow<'a, str>,
    #[serde(borrow)]
    paragraphs: Vec<LooseParagraph<'a>>,
}
object_only!(LooseDocument<'a> => LooseDocument, "an object (a document)");

#[derive(Deserialize)]
#[serde(remote = "Self")]
struct LooseParagraph<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    title: Cow<'a, str>,
    #[serde(borrow)]
    sentences: Vec<LooseSentence<'a>>,
}
object_only!(LooseParagraph<'a> => LooseParagraph, "an object (a paragraph)");

#[derive(Deserialize)]
#[serde(remote = "Self")]
struct LooseSentence<'a> {
    #[serde(borrow)]
    clauses: Vec<LooseClause<'a>>,
}
object_only!(LooseSentence<'a> => LooseSentence, "an object (a sentence)");

#[derive(Deserialize)]
#[serde(remote = "Self")]
struct LooseClause<'a> {
    #[serde(borrow)]
    text: Cow<'a, str>,
    /// Counted only: `IgnoredAny` is zero-sized, so a list of any length
    /// allocates nothing. The values are checked by the import type.
    citations: Vec<IgnoredAny>,
}
object_only!(LooseClause<'a> => LooseClause, "an object (a clause)");

fn count(
    path: &str,
    n: usize,
    (min, max): (usize, usize),
    reason: FailReason,
) -> Result<(), Failure> {
    if (min..=max).contains(&n) {
        Ok(())
    } else {
        Err(Failure::new(
            reason,
            format!("{path}: {n} items, {min} to {max}"),
        ))
    }
}

fn units(path: &str, value: &str, max: usize) -> Result<(), Failure> {
    let n = js_length(value);
    if (1..=max).contains(&n) {
        Ok(())
    } else {
        Err(Failure::new(
            FailReason::TextLength,
            format!("{path}: {n} UTF-16 code units, 1 to {max}"),
        ))
    }
}

impl LooseImport<'_> {
    /// The limits, in document order. Paths are built only on failure.
    fn limits(&self) -> Result<(), Failure> {
        use FailReason as R;
        count(
            "results",
            self.results.len(),
            (1, MAX_SECTIONS),
            R::ResultCount,
        )?;
        for (i, result) in self.results.iter().enumerate() {
            let doc = &result.report_data;
            let at = || format!("results[{i}].report_data");
            units_at(|| at() + ".id", &doc.id, MAX_ID_UNITS)?;
            units_at(|| at() + ".title", &doc.title, MAX_TITLE_UNITS)?;
            count_at(
                || at() + ".paragraphs",
                doc.paragraphs.len(),
                (1, MAX_PARAGRAPHS),
                R::ParagraphCount,
            )?;
            for (p, paragraph) in doc.paragraphs.iter().enumerate() {
                let at = || format!("{}.paragraphs[{p}]", at());
                units_at(|| at() + ".id", &paragraph.id, MAX_ID_UNITS)?;
                units_at(|| at() + ".title", &paragraph.title, MAX_TITLE_UNITS)?;
                count_at(
                    || at() + ".sentences",
                    paragraph.sentences.len(),
                    (1, MAX_SENTENCES),
                    R::SentenceCount,
                )?;
                for (s, sentence) in paragraph.sentences.iter().enumerate() {
                    let at = || format!("{}.sentences[{s}]", at());
                    count_at(
                        || at() + ".clauses",
                        sentence.clauses.len(),
                        (1, MAX_CLAUSES),
                        R::ClauseCount,
                    )?;
                    for (c, clause) in sentence.clauses.iter().enumerate() {
                        let at = || format!("{}.clauses[{c}]", at());
                        units_at(|| at() + ".text", &clause.text, MAX_CLAUSE_UNITS)?;
                        count_at(
                            || at() + ".citations",
                            clause.citations.len(),
                            (0, MAX_CITATIONS),
                            R::CitationCount,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn count_at(
    path: impl Fn() -> String,
    n: usize,
    range: (usize, usize),
    reason: FailReason,
) -> Result<(), Failure> {
    if (range.0..=range.1).contains(&n) {
        Ok(())
    } else {
        count(&path(), n, range, reason)
    }
}

fn units_at(path: impl Fn() -> String, value: &str, max: usize) -> Result<(), Failure> {
    // A string's UTF-16 length is never more than its UTF-8 length, and
    // both are zero together: text within the limit in bytes is within it in
    // code units, and needs no count.
    if (1..=max).contains(&value.len()) {
        Ok(())
    } else {
        units(&path(), value, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delphi_narrative_exchange::tests::{body as case_body, cases, named};
    use crate::delphi_narrative_exchange::SectionName;
    use serde_json::{json, Value};

    fn pack(sections: &[(&str, &[u32])]) -> Vec<ExportedSection> {
        sections
            .iter()
            .map(|(name, ids)| ExportedSection {
                section: SectionName::new(*name).unwrap(),
                citation_ids: ids.iter().copied().map(Tid::new).collect(),
            })
            .collect()
    }

    fn clause(text: &str, citations: Value) -> Value {
        json!({"text": text, "citations": citations})
    }

    fn document(paragraphs: Value) -> Value {
        json!({"id": "d", "title": "A title", "paragraphs": paragraphs})
    }

    fn paragraph(sentences: Value) -> Value {
        json!({"id": "p", "title": "A paragraph", "sentences": sentences})
    }

    /// One paragraph of one sentence of the given clauses.
    fn simple(clauses: Value) -> Value {
        document(json!([paragraph(json!([{"clauses": clauses}]))]))
    }

    fn result(section: &str, report_data: Value) -> Value {
        json!({"section": section, "report_data": report_data})
    }

    fn import(section: Value, results: Value) -> Value {
        json!({
            "schema_version": 1,
            "conversation_id": "demo",
            "report_id": "rdemo",
            "export_id": "external_00000000-0000-4000-8000-000000000000",
            "input_digest": "ab".repeat(32),
            "section": section,
            "model": "example-model 1.0",
            "results": results,
        })
    }

    fn bytes(v: &Value) -> Vec<u8> {
        serde_json::to_vec(v).unwrap()
    }

    /// One section `s` citing 1 and 2, against a pack where `s` may cite 1 to 3.
    fn base() -> Value {
        import(
            json!("s"),
            json!([result(
                "s",
                simple(json!([clause("Most agree.", json!([1, 2]))]))
            )]),
        )
    }
    fn base_pack() -> Vec<ExportedSection> {
        pack(&[("s", &[1, 2, 3])])
    }

    /// The section a body says it answers, when it names one in the pack's
    /// pattern: the record that agrees with the import.
    fn said(body: &[u8]) -> Option<SectionName> {
        serde_json::from_slice::<Value>(body)
            .ok()?
            .get("section")?
            .as_str()
            .and_then(|s| SectionName::new(s).ok())
    }

    fn agreeing(said: &Option<SectionName>) -> Exported<'_> {
        said.as_ref().map_or(Exported::WholePack, Exported::Section)
    }

    /// The reason, checked against a record that exported what the import
    /// says it answers (the tests of a record that disagrees name it).
    fn reason(body: &[u8], pack: &[ExportedSection]) -> Option<FailReason> {
        check_narrative(body, pack, agreeing(&said(body))).reason()
    }

    fn s(name: &str) -> SectionName {
        SectionName::new(name).unwrap()
    }

    #[test]
    fn a_narrative_within_its_pack_is_sealed_as_the_import_route_decodes_it() {
        let body = bytes(&base());
        let Verdict::Sealed(sealed) =
            check_narrative(&body, &base_pack(), Exported::Section(&s("s")))
        else {
            panic!("refused");
        };
        assert_eq!(sealed, NarrativeImport::decode(&body).unwrap());
    }

    /// The pack each case's own results name, with every id they cite.
    fn pack_of(body: &[u8]) -> Vec<ExportedSection> {
        let Ok(v) = serde_json::from_slice::<Value>(body) else {
            return pack(&[("s", &[])]);
        };
        fn cite(v: &Value, out: &mut Vec<u32>) {
            match v {
                Value::Object(m) => {
                    if let Some(Value::Array(ids)) = m.get("citations") {
                        out.extend(ids.iter().filter_map(Value::as_u64).map(|n| n as u32));
                    }
                    m.values().for_each(|v| cite(v, out));
                }
                Value::Array(a) => a.iter().for_each(|v| cite(v, out)),
                _ => {}
            }
        }
        let mut sections: Vec<(String, Vec<u32>)> = Vec::new();
        for r in v["results"].as_array().into_iter().flatten() {
            let Some(name) = r["section"]
                .as_str()
                .filter(|s| SectionName::new(*s).is_ok())
            else {
                continue;
            };
            if sections.iter().any(|(n, _)| n == name) {
                continue;
            }
            let mut ids = Vec::new();
            cite(&r["report_data"], &mut ids);
            sections.push((name.to_owned(), ids));
        }
        if sections.is_empty() {
            sections.push(("s".to_owned(), Vec::new()));
        }
        sections
            .into_iter()
            .map(|(name, ids)| ExportedSection {
                section: SectionName::new(name).unwrap(),
                citation_ids: ids.into_iter().map(Tid::new).collect(),
            })
            .collect()
    }

    #[test]
    fn the_shared_bodies_seal_and_fail_as_the_import_route_takes_them() {
        let c = cases();
        let mut counted = (0, 0);
        for (name, case) in named(&c, "accepted") {
            // Checked as a whole-pack export of the sections its results
            // name: some cases vary only the top-level section, which here
            // names what was exported.
            let mut v: Value = serde_json::from_slice(&case_body(case, &c["base"])).unwrap();
            v["section"] = Value::Null;
            let body = bytes(&v);
            // What the schema takes, the check's schema and limits take:
            // whether the results then fit the pack is the results checks'
            // (one case repeats a section 99 times, as Node's schema allows).
            let verdict = check_narrative(&body, &pack_of(&body), Exported::WholePack);
            assert!(
                !matches!(
                    verdict.reason(),
                    Some(
                        FailReason::ImportTooLarge
                            | FailReason::NotTheImportSchema
                            | FailReason::ResultCount
                            | FailReason::ParagraphCount
                            | FailReason::SentenceCount
                            | FailReason::ClauseCount
                            | FailReason::CitationCount
                            | FailReason::TextLength
                    )
                ),
                "{name}: {verdict:?}"
            );
            counted.0 += 1;
        }
        for (name, case) in named(&c, "refused").chain(named(&c, "rust_stricter")) {
            let body = case_body(case, &c["base"]);
            // Against a pack and a record that agree with the body, so it
            // fails for its schema or a limit and for nothing after them.
            let pack = pack_of(&body);
            let said = said(&body).filter(|n| pack.iter().any(|p| p.section == *n));
            let verdict = check_narrative(&body, &pack, agreeing(&said));
            assert!(
                matches!(
                    verdict.reason(),
                    Some(
                        FailReason::ImportTooLarge
                            | FailReason::NotTheImportSchema
                            | FailReason::ResultCount
                            | FailReason::ParagraphCount
                            | FailReason::SentenceCount
                            | FailReason::ClauseCount
                            | FailReason::CitationCount
                            | FailReason::TextLength
                    )
                ),
                "{name}: {verdict:?}"
            );
            counted.1 += 1;
        }
        assert_eq!(counted, (24, 89));
    }

    #[test]
    fn results_are_held_to_the_pack_as_nodes_validate_results_holds_them() {
        let c = cases();
        let mut n = 0;
        for (name, case) in named(&c, "results_checks") {
            // A whole-pack export: the exported sections are the case's.
            let mut v: Value = serde_json::from_slice(&case_body(case, &c["base"])).unwrap();
            v["section"] = Value::Null;
            let exported: Vec<ExportedSection> = case["exported"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| ExportedSection {
                    section: SectionName::new(s["section"].as_str().unwrap()).unwrap(),
                    citation_ids: serde_json::from_value(s["citation_ids"].clone()).unwrap(),
                })
                .collect();
            let verdict = match check_narrative(&bytes(&v), &exported, Exported::WholePack) {
                Verdict::Sealed(_) => "accepted",
                Verdict::Failed(_) => "refused",
            };
            assert_eq!(verdict, case["verdict"], "{name}");
            n += 1;
        }
        assert_eq!(n, 8);
    }

    /// A document at every limit at once: 20 paragraphs, the first of 30
    /// sentences, its first of 30 clauses, its first citing 100 comments
    /// with 4000 UTF-16 code units of text; ids of 100 and titles of 500.
    fn at_the_limits() -> (Value, Vec<ExportedSection>) {
        let ids: Vec<u32> = (0..100).collect();
        let big = clause(&"\u{1F600}".repeat(2000), json!(ids));
        let mut clauses = vec![clause("c", json!([])); 30];
        clauses[0] = big;
        let mut sentences = vec![json!({"clauses": [clause("c", json!([]))]}); 30];
        sentences[0] = json!({ "clauses": clauses });
        let mut paragraphs = vec![paragraph(json!([{"clauses": [clause("c", json!([]))]}])); 20];
        paragraphs[0] =
            json!({"id": "i".repeat(100), "title": "t".repeat(500), "sentences": sentences});
        let doc =
            json!({"id": "i".repeat(100), "title": "\u{e9}".repeat(500), "paragraphs": paragraphs});
        (
            import(json!("s"), json!([result("s", doc)])),
            pack(&[("s", &ids)]),
        )
    }

    #[test]
    fn a_document_at_every_limit_is_sealed_and_one_past_any_limit_names_it() {
        use FailReason as R;
        let (v, p) = at_the_limits();
        assert_eq!(reason(&bytes(&v), &p), None);
        let d = "/results/0/report_data";
        let past: [(&str, Value, R); 15] = [
            (
                "/paragraphs",
                json!(vec![
                    paragraph(
                        json!([{"clauses": [clause("c", json!([]))]}])
                    );
                    21
                ]),
                R::ParagraphCount,
            ),
            ("/paragraphs", json!([]), R::ParagraphCount),
            (
                "/paragraphs/1/sentences",
                json!(vec![json!({"clauses": [clause("c", json!([]))]}); 31]),
                R::SentenceCount,
            ),
            ("/paragraphs/1/sentences", json!([]), R::SentenceCount),
            (
                "/paragraphs/1/sentences/0/clauses",
                json!(vec![clause("c", json!([])); 31]),
                R::ClauseCount,
            ),
            (
                "/paragraphs/1/sentences/0/clauses",
                json!([]),
                R::ClauseCount,
            ),
            (
                "/paragraphs/1/sentences/0/clauses/0/citations",
                json!((0..101).collect::<Vec<u32>>()),
                R::CitationCount,
            ),
            (
                "/paragraphs/0/sentences/0/clauses/0/text",
                json!("\u{1F600}".repeat(2000) + "x"),
                R::TextLength,
            ),
            (
                "/paragraphs/0/sentences/0/clauses/0/text",
                json!("\u{e9}".repeat(4001)),
                R::TextLength,
            ),
            (
                "/paragraphs/0/sentences/0/clauses/0/text",
                json!(""),
                R::TextLength,
            ),
            ("/paragraphs/0/title", json!("t".repeat(501)), R::TextLength),
            ("/paragraphs/0/id", json!("i".repeat(101)), R::TextLength),
            ("/paragraphs/0/id", json!(""), R::TextLength),
            ("/title", json!("\u{e9}".repeat(501)), R::TextLength),
            ("/id", json!("i".repeat(101)), R::TextLength),
        ];
        for (path, value, want) in past {
            let mut v = v.clone();
            *v.pointer_mut(&format!("{d}{path}")).unwrap() = value;
            assert_eq!(reason(&bytes(&v), &p), Some(want), "{path}");
        }
        // 4000 two-byte characters are 4000 code units: within the limit.
        let mut v = v.clone();
        *v.pointer_mut(&format!("{d}/paragraphs/0/sentences/0/clauses/0/text"))
            .unwrap() = json!("\u{e9}".repeat(4000));
        assert_eq!(reason(&bytes(&v), &p), None);
    }

    #[test]
    fn nesting_far_past_the_schema_fails_without_exhausting_the_stack() {
        let p = base_pack();
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let deep_object = format!("{}1{}", "{\"a\":".repeat(100_000), "}".repeat(100_000));
        let base = String::from_utf8(bytes(&base())).unwrap();
        let places = [
            base.replace("\"citations\":[1,2]", &format!("\"citations\":{deep}")),
            base.replace("\"citations\":[1,2]", &format!("\"citations\":[1,{deep}]")),
            format!("{{\"extra\":{deep},{}", &base[1..]),
            format!("{{\"extra\":{deep_object},{}", &base[1..]),
            base.replace(
                "\"report_data\":{",
                &format!("\"report_data\":{{\"extra\":{deep},"),
            ),
            deep.clone(),
            // The schema's own depth with one more level of arrays.
            base.replace("\"citations\":[1,2]", "\"citations\":[[1],2]"),
        ];
        for (i, body) in places.iter().enumerate() {
            assert_eq!(
                reason(body.as_bytes(), &p),
                Some(FailReason::NotTheImportSchema),
                "place {i}"
            );
        }
    }

    #[test]
    fn a_huge_citation_list_is_refused_by_its_count() {
        let ids: Vec<u32> = (0..150_000).collect();
        let v = import(
            json!("s"),
            json!([result("s", simple(json!([clause("x", json!(ids))])))]),
        );
        let body = bytes(&v);
        assert!(body.len() < MAX_IMPORT_BYTES);
        let p = pack(&[("s", &ids)]);
        let Verdict::Failed(f) = check_narrative(&body, &p, Exported::Section(&s("s"))) else {
            panic!("sealed");
        };
        assert_eq!(f.reason, FailReason::CitationCount);
        assert!(f.detail.contains("150000 items, 0 to 100"), "{}", f.detail);
    }

    #[test]
    fn every_section_named_is_in_the_pack_once_and_every_export_is_covered() {
        use FailReason as R;
        let r = |s: &str, id: u32| result(s, simple(json!([clause("x", json!([id]))])));
        let ab = pack(&[("a", &[1]), ("b", &[2])]);
        let (a, b, z) = (s("a"), s("b"), s("z"));
        let whole = Exported::WholePack;
        let cases: [(Value, Exported, Value, Option<R>); 14] = [
            (json!(null), whole, json!([r("a", 1), r("b", 2)]), None),
            (json!(null), whole, json!([r("b", 2), r("a", 1)]), None),
            (json!("a"), Exported::Section(&a), json!([r("a", 1)]), None),
            (json!("b"), Exported::Section(&b), json!([r("b", 2)]), None),
            (
                json!("z"),
                Exported::Section(&a),
                json!([r("a", 1)]),
                Some(R::UnknownSection),
            ),
            (
                json!("z"),
                whole,
                json!([r("a", 1)]),
                Some(R::UnknownSection),
            ),
            (
                json!(null),
                whole,
                json!([r("a", 1), r("z", 2)]),
                Some(R::UnknownSection),
            ),
            (
                json!("a"),
                Exported::Section(&a),
                json!([r("a", 1), r("b", 2)]),
                Some(R::SectionNotExported),
            ),
            (
                json!(null),
                whole,
                json!([r("a", 1), r("a", 1)]),
                Some(R::DuplicateSection),
            ),
            (
                json!(null),
                whole,
                json!([r("a", 1)]),
                Some(R::SectionsMissing),
            ),
            // The record, not the import, says what was exported: an import
            // that names one section of a whole-pack export is not held to
            // that section alone, and the other way round.
            (
                json!("a"),
                whole,
                json!([r("a", 1)]),
                Some(R::SectionNotExported),
            ),
            (
                json!(null),
                Exported::Section(&a),
                json!([r("a", 1)]),
                Some(R::SectionNotExported),
            ),
            (
                json!("b"),
                Exported::Section(&a),
                json!([r("b", 2)]),
                Some(R::SectionNotExported),
            ),
            // A record naming a section the pack lacks: the record is wrong.
            (
                json!("z"),
                Exported::Section(&z),
                json!([r("a", 1)]),
                Some(R::PackInvalid),
            ),
        ];
        for (section, exported, results, want) in cases {
            let v = import(section.clone(), results.clone());
            assert_eq!(
                check_narrative(&bytes(&v), &ab, exported).reason(),
                want,
                "{section} {exported:?} {results}"
            );
        }
        // A duplicate is found before the section it leaves uncovered.
        let v = import(json!(null), json!([r("b", 2), r("b", 2)]));
        assert_eq!(reason(&bytes(&v), &ab), Some(R::DuplicateSection));
        // The disagreement is named, with both sides.
        let v = import(json!("a"), json!([r("a", 1)]));
        let Verdict::Failed(f) = check_narrative(&bytes(&v), &ab, whole) else {
            panic!("sealed");
        };
        assert_eq!(
            f.detail,
            "the import answers section a; the export was the whole pack"
        );
    }

    #[test]
    fn a_citation_outside_its_own_sections_pack_fails_even_when_another_section_has_it() {
        use FailReason as R;
        let ab = pack(&[("a", &[1, 2147483647]), ("b", &[2])]);
        let cite = |c: Value| {
            bytes(&import(
                json!("a"),
                json!([result("a", simple(json!([clause("x", c)])))]),
            ))
        };
        assert_eq!(reason(&cite(json!([1, 2147483647])), &ab), None);
        assert_eq!(
            reason(&cite(json!([1, 2])), &ab),
            Some(R::CitationOutsidePack)
        );
        assert_eq!(reason(&cite(json!([3])), &ab), Some(R::CitationOutsidePack));
        assert_eq!(reason(&cite(json!([0])), &ab), Some(R::CitationOutsidePack));
        let only_a = pack(&[("a", &[1])]);
        assert_eq!(
            reason(&cite(json!([2147483647])), &only_a),
            Some(R::CitationOutsidePack)
        );
        // Not comment ids at all: the import type refuses them.
        for c in [
            "[-1]",
            "[2147483648]",
            "[1.5]",
            "[\"1\"]",
            "[null]",
            "[1e400]",
        ] {
            let body = String::from_utf8(cite(json!([1])))
                .unwrap()
                .replace("\"citations\":[1]", &format!("\"citations\":{c}"));
            assert_eq!(
                reason(body.as_bytes(), &ab),
                Some(R::NotTheImportSchema),
                "{c}"
            );
        }
        // JavaScript reads 1.0 as the integer 1.
        let body = String::from_utf8(cite(json!([1])))
            .unwrap()
            .replace("\"citations\":[1]", "\"citations\":[1.0]");
        assert_eq!(reason(body.as_bytes(), &ab), None);
        // The failure names the comment and where it was cited.
        let Verdict::Failed(f) =
            check_narrative(&cite(json!([1, 2])), &ab, Exported::Section(&s("a")))
        else {
            panic!("sealed");
        };
        assert_eq!(
            f.detail,
            "results[0].report_data.paragraphs[0].sentences[0].clauses[0]: comment 2 is not in section a of the pack"
        );
    }

    #[test]
    fn results_sizes_and_the_pack_itself_are_bounded() {
        use FailReason as R;
        let p = base_pack();
        let one = result("s", simple(json!([clause("x", json!([1]))])));
        assert_eq!(
            reason(&bytes(&import(json!(null), json!([]))), &p),
            Some(R::ResultCount)
        );
        let many: Vec<Value> = (0..100).map(|_| one.clone()).collect();
        assert_eq!(
            reason(&bytes(&import(json!(null), json!(many))), &p),
            Some(R::ResultCount)
        );

        // The raw bound comes first; padding to exactly 1 MiB is still taken.
        let body = bytes(&base());
        let mut padded = body.clone();
        padded.extend(std::iter::repeat_n(b' ', MAX_IMPORT_BYTES - body.len()));
        assert_eq!(reason(&padded, &p), None);
        padded.push(b' ');
        assert_eq!(reason(&padded, &p), Some(R::ImportTooLarge));

        // One result over 250,000 bytes: 90 clauses of 4000 characters.
        let clauses = vec![clause(&"z".repeat(4000), json!([])); 30];
        let sentences = vec![json!({ "clauses": clauses }); 3];
        let big = import(
            json!("s"),
            json!([result("s", document(json!([paragraph(json!(sentences))])))]),
        );
        assert_eq!(reason(&bytes(&big), &p), Some(R::ResultTooLarge));

        let body = bytes(&base());
        assert_eq!(reason(&body, &[]), Some(R::PackInvalid));
        assert_eq!(
            reason(&body, &pack(&[("s", &[1]), ("s", &[2])])),
            Some(R::PackInvalid)
        );
    }

    #[test]
    fn what_is_not_the_import_schema_fails_as_such_and_the_detail_is_bounded() {
        let p = base_pack();
        let long_key = format!("{{\"{}\":1}}", "k".repeat(10_000));
        let mut unknown = base();
        unknown["results"][0]["report_data"]["paragraphs"][0]["extra"] = json!(1);
        let mut missing = base();
        missing.as_object_mut().unwrap().remove("model");
        for body in [
            b"".to_vec(),
            b"null".to_vec(),
            b"[]".to_vec(),
            b"{".to_vec(),
            b"\xff\xfe".to_vec(),
            long_key.into_bytes(),
            bytes(&unknown),
            bytes(&missing),
        ] {
            let Verdict::Failed(f) = check_narrative(&body, &p, Exported::Section(&s("s"))) else {
                panic!("sealed");
            };
            assert_eq!(f.reason, FailReason::NotTheImportSchema);
            assert!(f.detail.chars().count() <= MAX_DETAIL_CHARS);
        }
    }

    #[test]
    fn an_array_in_place_of_any_object_fails_as_not_the_import_schema() {
        let p = base_pack();
        let base = base();
        let r = "/results/0".to_owned();
        let d = "/results/0/report_data";
        let places: [(String, Value); 7] = [
            (r.clone(), json!(["s", base["results"][0]["report_data"]])),
            (
                d.to_owned(),
                json!(["d", "A title", [{"id": "p", "title": "A paragraph", "sentences": [{"clauses": [{"text": "x", "citations": [1]}]}]}]]),
            ),
            (
                format!("{d}/paragraphs/0"),
                json!(["p", "A paragraph", [{"clauses": [{"text": "x", "citations": [1]}]}]]),
            ),
            (
                format!("{d}/paragraphs/0/sentences/0"),
                json!([[{"text": "x", "citations": [1]}]]),
            ),
            (
                format!("{d}/paragraphs/0/sentences/0/clauses/0"),
                json!(["x", [1]]),
            ),
            // Every level of the document at once.
            (
                d.to_owned(),
                json!(["d", "t", [["p", "t", [[[["x", [1]]]]]]]]),
            ),
            // The result and its document both.
            (r, json!(["s", ["d", "t", [["p", "t", [[[["x", [1]]]]]]]]])),
        ];
        for (path, value) in places {
            let mut v = base.clone();
            *v.pointer_mut(&path).unwrap() = value;
            let body = bytes(&v);
            assert_eq!(
                reason(&body, &p),
                Some(FailReason::NotTheImportSchema),
                "{path}"
            );
            assert!(NarrativeImport::decode(&body).is_err(), "{path}: decoded");
        }
        // The whole body as an array, its fields in order.
        let fields: Vec<Value> = [
            "schema_version",
            "conversation_id",
            "report_id",
            "export_id",
            "input_digest",
            "section",
            "model",
            "results",
        ]
        .iter()
        .map(|k| base[*k].clone())
        .collect();
        let body = bytes(&Value::Array(fields));
        assert_eq!(reason(&body, &p), Some(FailReason::NotTheImportSchema));
        assert!(NarrativeImport::decode(&body).is_err());
    }

    #[test]
    fn a_detail_quoting_the_import_carries_no_control_character() {
        let p = base_pack();
        let mut v = base();
        v["results"][0]["report_data"]["\u{1b}[31m\nforged line\r\u{7}"] = json!(1);
        let Verdict::Failed(f) = check_narrative(&bytes(&v), &p, Exported::Section(&s("s"))) else {
            panic!("sealed");
        };
        assert_eq!(f.reason, FailReason::NotTheImportSchema);
        assert!(!f.detail.chars().any(char::is_control), "{}", f.detail);
        assert!(
            f.detail.contains("\\u{1b}[31m\\nforged line"),
            "{}",
            f.detail
        );
        assert!(f.detail.chars().count() <= MAX_DETAIL_CHARS);
    }

    #[test]
    fn the_reasons_are_closed_and_each_has_its_own_word() {
        let words: HashSet<&str> = FailReason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(words.len(), FailReason::ALL.len());
        for r in FailReason::ALL {
            // A new variant must be added to ALL: this match has no wildcard.
            match r {
                FailReason::ImportTooLarge
                | FailReason::NotTheImportSchema
                | FailReason::ResultCount
                | FailReason::ParagraphCount
                | FailReason::SentenceCount
                | FailReason::ClauseCount
                | FailReason::CitationCount
                | FailReason::TextLength
                | FailReason::ResultTooLarge
                | FailReason::PackInvalid
                | FailReason::UnknownSection
                | FailReason::SectionNotExported
                | FailReason::DuplicateSection
                | FailReason::SectionsMissing
                | FailReason::CitationOutsidePack => {}
            }
            assert!(r
                .as_str()
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'_'));
        }
    }
}
