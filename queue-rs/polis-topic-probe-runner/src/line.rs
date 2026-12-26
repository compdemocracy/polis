//! The checks on the one line the comparison program prints
//! (`polis-topic-compare.observation/2`). The line is accepted only when
//! every check holds; otherwise the runner writes `not_compared` with the
//! reason `line_inconsistent` and the name of the first check that failed.
//!
//! The program's own README holds the line's keys, the ten stages, the six
//! verdicts and the order of the line's verdict; the reasons below are the
//! fixed words of its source (`math-rs/polis-topic-compare/src`). A word that
//! is not one of them, a stage that is not one of the ten, a verdict a stage
//! cannot say, or a line whose verdict is not the worst of its stages is not
//! relayed.

use crate::strict::{self, JsonError};
use serde_json::{Map, Value};

/// The line's schema.
pub const LINE_SCHEMA: &str = "polis-topic-compare.observation/2";
/// The longest line accepted, its newline counted.
pub const MAX_LINE_BYTES: usize = 4096;

/// Every key of the line, each on every line.
pub const KEYS: [&str; 39] = [
    "attempt_id",
    "chain",
    "chain_identical",
    "compare_ms",
    "counts",
    "env",
    "evoc_ms",
    "evoc_trees",
    "evoc_trees_source",
    "fingerprints",
    "first_differing",
    "fma",
    "geometry_ms",
    "inputs_digest",
    "job_id",
    "keywords_ms",
    "layer_measures",
    "map_measures",
    "measured",
    "model",
    "no_port",
    "peak_alloc_bytes",
    "peak_rss_bytes",
    "python_comments",
    "python_fell_back",
    "python_fell_back_source",
    "read_ms",
    "reasons",
    "replay",
    "rule",
    "run_id",
    "rust_fell_back",
    "schema",
    "seed",
    "shortened",
    "tie_classes",
    "tie_evidence",
    "umap_ms",
    "verdict",
];

/// The six verdicts, from best to worst: the line's verdict is the worst its
/// stages say, so `equal` only when all ten are `equal`. `measured` and
/// `tie` never count as agreement.
pub const VERDICTS: [&str; 6] = [
    "equal",
    "tie",
    "measured",
    "not_compared",
    "rust_declined",
    "differs",
];

/// What a replayed stage, or a part with no ported routine, can say.
const EXACT: &[&str] = &["equal", "differs", "not_compared", "rust_declined"];
/// The keywords may also say `tie`.
const KEYWORDS: &[&str] = &["equal", "tie", "differs", "not_compared", "rust_declined"];
/// The chain's own map and layers say `equal` or `measured`, never
/// `differs` or `tie`.
const CHAIN: &[&str] = &["equal", "measured", "not_compared", "rust_declined"];

/// The ten stages: the group on the line, the stage, what it can say.
pub const STAGES: [(&str, &str, &[&str]); 10] = [
    ("replay", "graph", EXACT),
    ("replay", "assignments", EXACT),
    ("replay", "topics", EXACT),
    ("replay", "keywords", KEYWORDS),
    ("no_port", "distances", EXACT),
    ("no_port", "confidences", EXACT),
    ("no_port", "centroids", EXACT),
    ("no_port", "links", EXACT),
    ("chain", "map", CHAIN),
    ("chain", "layers", CHAIN),
];

/// The three groups and how many stages each holds.
const GROUPS: [(&str, usize); 3] = [("replay", 4), ("no_port", 4), ("chain", 2)];

/// The fixed reasons of a stage that says `not_compared`.
pub const NOT_COMPARED_REASONS: &[&str] = &[
    "above_limit",
    "comments_digest_mismatch",
    "comments_malformed",
    "comments_missing",
    "comments_out_of_order",
    "conversation_id_mixed",
    "count_mismatch",
    "count_missing",
    "digest_mismatch",
    "dims_unsupported",
    "embeddings_missing",
    "family_malformed",
    "family_missing",
    "file_missing",
    "file_over_bound",
    "file_unreadable",
    "ids_not_unique",
    "ids_out_of_order",
    "layers_beyond_stored",
    "layers_malformed",
    "manifest_digest_mismatch",
    "manifest_malformed",
    "manifest_mismatch",
    "memory_limit",
    "no_directory",
    "position_missing",
    "position_not_float32",
    "python_count_absent",
    "python_count_mismatch",
    "python_count_null",
    "python_count_truncated",
    "python_count_unread",
    "python_count_unreadable",
    "python_count_unrecorded",
    "request_invalid",
    "request_missing",
    "request_over_bound",
    "request_schema",
    "request_unreadable",
    "rust_panicked",
    "rust_position_not_finite",
    "seed_missing",
    "spool_descriptor_mismatch",
    "spool_malformed",
    "text_missing",
    "text_not_bound",
    "time_limit",
    "too_few_comments",
    "tree_count_absent",
    "tree_count_null",
    "tree_count_truncated",
    "tree_count_unread",
    "tree_count_unreadable",
    "tree_count_unrecorded",
    "vector_missing",
    "vector_not_finite",
];

/// The fixed refusals of a stage that says `rust_declined`: the numerics
/// library's named refusals as the program names them.
pub const DECLINED_REASONS: &[&str] = &[
    "codec_refused",
    "evoc_neighbours_not_ported",
    "evoc_not_ported",
    "geometry_id_count",
    "geometry_layer_length",
    "geometry_no_layers",
    "geometry_nonfinite_map",
    "geometry_refused",
    "geometry_text_count",
    "graph_empty",
    "graph_no_features",
    "graph_not_finite",
    "keywords_empty_vocabulary",
    "keywords_length_mismatch",
    "kmeans_bad_shape",
    "kmeans_not_built",
    "kmeans_not_finite",
    "kmeans_too_few_samples",
    "label_out_of_range",
    "layout_component_affinity",
    "layout_disconnected",
    "layout_empty_graph",
    "layout_meta_arpack",
    "layout_meta_shape",
    "layout_meta_threaded_lu",
    "layout_meta_too_few",
    "layout_no_positive_distance",
    "layout_too_small",
    "number_refused",
];

/// Which run a line must be about: the request's ids (defined with the
/// request, which the reader shares).
pub use crate::request::Identity;

/// The first check a line failed: the fixed word the runner writes beside
/// `line_inconsistent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// Not exactly one line of at most [`MAX_LINE_BYTES`] ending in a newline.
    NotOneLine,
    /// Not one JSON value.
    NotJson,
    /// An object, at some depth, holds a key twice.
    DuplicateKey,
    /// Not an object.
    NotObject,
    /// Another schema.
    Schema,
    /// Not exactly the line's keys.
    Keys,
    /// Another run's env, job, run or attempt.
    Identity,
    /// A group that is not its stages, or a verdict that stage cannot say.
    Stages,
    /// A reason missing, extra, or not one of the fixed words.
    Reasons,
    /// `measured` is not the count of the chain's stages that say it.
    Measured,
    /// `chain_identical` does not say what the chain's stages say: `true`
    /// for a stage that says `equal`, `false` for `measured`, null for
    /// `not_compared` or `rust_declined`.
    ChainIdentical,
    /// The line's verdict is not the worst of its stages.
    Verdict,
}

impl Check {
    pub fn as_str(self) -> &'static str {
        match self {
            Check::NotOneLine => "not_one_line",
            Check::NotJson => "not_json",
            Check::DuplicateKey => "duplicate_key",
            Check::NotObject => "not_object",
            Check::Schema => "schema",
            Check::Keys => "keys",
            Check::Identity => "identity",
            Check::Stages => "stages",
            Check::Reasons => "reasons",
            Check::Measured => "measured",
            Check::ChainIdentical => "chain_identical",
            Check::Verdict => "verdict",
        }
    }
}

fn rank(verdict: &str) -> Option<usize> {
    VERDICTS.iter().position(|v| *v == verdict)
}

/// The line's verdict when every check holds. `bytes` is everything the
/// program wrote to its standard output.
pub fn check(bytes: &[u8], identity: &Identity) -> Result<String, Check> {
    if bytes.len() > MAX_LINE_BYTES
        || bytes.last() != Some(&b'\n')
        || bytes.iter().filter(|&&b| b == b'\n').count() != 1
    {
        return Err(Check::NotOneLine);
    }
    let value = strict::parse(bytes).map_err(|e| match e {
        JsonError::Duplicate => Check::DuplicateKey,
        JsonError::Invalid => Check::NotJson,
    })?;
    let line = value.as_object().ok_or(Check::NotObject)?;
    if line.get("schema").and_then(Value::as_str) != Some(LINE_SCHEMA) {
        return Err(Check::Schema);
    }
    if line.len() != KEYS.len() || KEYS.iter().any(|k| !line.contains_key(*k)) {
        return Err(Check::Keys);
    }
    for (key, expected) in identity.fields() {
        if line.get(key).and_then(Value::as_str) != Some(expected) {
            return Err(Check::Identity);
        }
    }
    let stages = stages_of(line)?;
    reasons_hold(line, &stages)?;
    let measured = stages
        .iter()
        .filter(|(group, _, verdict)| *group == "chain" && *verdict == "measured")
        .count();
    if line.get("measured").and_then(Value::as_u64) != Some(measured as u64) {
        return Err(Check::Measured);
    }
    identical_holds(line, &stages)?;
    let worst = stages
        .iter()
        .filter_map(|(_, _, verdict)| rank(verdict))
        .max()
        .ok_or(Check::Stages)?;
    let verdict = line
        .get("verdict")
        .and_then(Value::as_str)
        .ok_or(Check::Verdict)?;
    if rank(verdict) != Some(worst) {
        return Err(Check::Verdict);
    }
    Ok(verdict.to_owned())
}

/// The ten stages' verdicts, each checked against what its stage can say;
/// each group must hold exactly its stages.
fn stages_of(line: &Map<String, Value>) -> Result<Vec<(&'static str, &'static str, &str)>, Check> {
    for (group, count) in GROUPS {
        let stages = line
            .get(group)
            .and_then(Value::as_object)
            .ok_or(Check::Stages)?;
        if stages.len() != count {
            return Err(Check::Stages);
        }
    }
    STAGES
        .iter()
        .map(|&(group, stage, allowed)| {
            let verdict = line
                .get(group)
                .and_then(|g| g.get(stage))
                .and_then(Value::as_str)
                .ok_or(Check::Stages)?;
            if allowed.contains(&verdict) {
                Ok((group, stage, verdict))
            } else {
                Err(Check::Stages)
            }
        })
        .collect()
}

/// `chain_identical` holds the chain's two stages and says, for each, what
/// the program decides that stage's verdict by (bit for bit the same map,
/// the same layers): `true` exactly when the stage says `equal`, `false`
/// when it says `measured`, and null when the stage was not compared or
/// Rust declined it.
fn identical_holds(line: &Map<String, Value>, stages: &[(&str, &str, &str)]) -> Result<(), Check> {
    let identical = line
        .get("chain_identical")
        .and_then(Value::as_object)
        .ok_or(Check::ChainIdentical)?;
    let chain: Vec<_> = stages
        .iter()
        .filter(|(group, _, _)| *group == "chain")
        .collect();
    if identical.len() != chain.len() {
        return Err(Check::ChainIdentical);
    }
    for (_, stage, verdict) in chain {
        let expected = match *verdict {
            "equal" => Value::Bool(true),
            "measured" => Value::Bool(false),
            _ => Value::Null,
        };
        if identical.get(*stage) != Some(&expected) {
            return Err(Check::ChainIdentical);
        }
    }
    Ok(())
}

/// `reasons` names exactly the stages that say `not_compared` or
/// `rust_declined`, each with a word of the fixed set for its verdict.
fn reasons_hold(line: &Map<String, Value>, stages: &[(&str, &str, &str)]) -> Result<(), Check> {
    let reasons = line
        .get("reasons")
        .and_then(Value::as_object)
        .ok_or(Check::Reasons)?;
    let mut expected = 0;
    for (_, stage, verdict) in stages {
        let words = match *verdict {
            "not_compared" => NOT_COMPARED_REASONS,
            "rust_declined" => DECLINED_REASONS,
            _ => continue,
        };
        expected += 1;
        let word = reasons
            .get(*stage)
            .and_then(Value::as_str)
            .ok_or(Check::Reasons)?;
        if !words.contains(&word) {
            return Err(Check::Reasons);
        }
    }
    if reasons.len() != expected {
        return Err(Check::Reasons);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The contract fixture: the line the program prints for the fixture's
    /// request, and the request it answers.
    const LINE: &[u8] = include_bytes!("../tests/fixtures/contract/line.json");
    const REQUEST: &[u8] = include_bytes!("../tests/fixtures/contract/request.json");

    fn identity() -> Identity {
        match crate::request::identity_of(REQUEST) {
            Ok(identity) => identity,
            Err(e) => panic!("{e}"),
        }
    }

    fn fixture() -> Value {
        match serde_json::from_slice(LINE) {
            Ok(v) => v,
            Err(e) => panic!("{e}"),
        }
    }

    fn bytes(v: &Value) -> Vec<u8> {
        let mut out = v.to_string().into_bytes();
        out.push(b'\n');
        out
    }

    fn with(edit: impl Fn(&mut Value)) -> Vec<u8> {
        let mut v = fixture();
        edit(&mut v);
        bytes(&v)
    }

    /// Every stage `equal`: the only line that counts as agreeing.
    fn all_equal(v: &mut Value) {
        v["chain"]["map"] = json!("equal");
        v["chain"]["layers"] = json!("equal");
        v["chain_identical"] = json!({"map": true, "layers": true});
        v["measured"] = json!(0);
        v["verdict"] = json!("equal");
    }

    #[test]
    fn the_contract_fixture_s_line_is_accepted_as_measured() {
        assert_eq!(check(LINE, &identity()), Ok("measured".to_owned()));
    }

    #[test]
    fn a_line_of_ten_equal_stages_is_equal() {
        assert_eq!(check(&with(all_equal), &identity()), Ok("equal".to_owned()));
    }

    #[test]
    fn equal_with_one_measured_stage_is_inconsistent() {
        let line = with(|v| {
            all_equal(v);
            v["chain"]["layers"] = json!("measured");
        });
        // The count says no stage is measured: that check comes first.
        assert_eq!(check(&line, &identity()), Err(Check::Measured));
        let line = with(|v| {
            all_equal(v);
            v["chain"]["layers"] = json!("measured");
            v["chain_identical"]["layers"] = json!(false);
            v["measured"] = json!(1);
        });
        assert_eq!(check(&line, &identity()), Err(Check::Verdict));
    }

    #[test]
    fn equal_stages_must_say_identical_and_measured_ones_must_not() {
        // The reader's case: every stage equal, the verdict equal, and both
        // chain flags false.
        let line = with(|v| {
            all_equal(v);
            v["chain_identical"] = json!({"map": false, "layers": false});
        });
        assert_eq!(check(&line, &identity()), Err(Check::ChainIdentical));
        for (flags, ok) in [
            (json!({"map": true, "layers": true}), true),
            (json!({"map": true, "layers": false}), false),
            (json!({"map": null, "layers": true}), false),
            (json!({"map": true}), false),
            (json!({"map": true, "layers": true, "graph": true}), false),
            (json!(null), false),
        ] {
            let line = with(|v| {
                all_equal(v);
                v["chain_identical"] = flags.clone();
            });
            assert_eq!(check(&line, &identity()).is_ok(), ok, "{flags}");
        }
        // Measured stages say false; a stage not compared says null.
        let line = with(|v| v["chain_identical"] = json!({"map": true, "layers": false}));
        assert_eq!(check(&line, &identity()), Err(Check::ChainIdentical));
        let line = with(|v| {
            v["chain"]["layers"] = json!("not_compared");
            v["chain_identical"] = json!({"map": false, "layers": null});
            v["measured"] = json!(1);
            v["verdict"] = json!("not_compared");
            v["reasons"] = json!({"layers": "tree_count_unrecorded"});
        });
        assert_eq!(check(&line, &identity()), Ok("not_compared".to_owned()));
        let line = with(|v| {
            v["chain"]["layers"] = json!("not_compared");
            v["chain_identical"] = json!({"map": false, "layers": false});
            v["measured"] = json!(1);
            v["verdict"] = json!("not_compared");
            v["reasons"] = json!({"layers": "tree_count_unrecorded"});
        });
        assert_eq!(check(&line, &identity()), Err(Check::ChainIdentical));
    }

    #[test]
    fn the_verdict_must_be_the_worst_of_the_stages() {
        for (verdict, ok) in [
            ("equal", false),
            ("tie", false),
            ("measured", true),
            ("not_compared", false),
            ("differs", false),
        ] {
            let line = with(|v| v["verdict"] = json!(verdict));
            assert_eq!(check(&line, &identity()).is_ok(), ok, "{verdict}");
        }
        let line = with(|v| {
            v["replay"]["keywords"] = json!("tie");
            v["verdict"] = json!("tie");
        });
        assert_eq!(check(&line, &identity()), Err(Check::Verdict));
        let line = with(|v| {
            v["replay"]["graph"] = json!("differs");
            v["verdict"] = json!("differs");
        });
        assert_eq!(check(&line, &identity()), Ok("differs".to_owned()));
    }

    #[test]
    fn another_run_s_identity_is_inconsistent() {
        for key in ["env", "job_id", "run_id", "attempt_id"] {
            let line = with(|v| v[key] = json!("00000000-0000-4000-8000-0000000000ff"));
            assert_eq!(check(&line, &identity()), Err(Check::Identity), "{key}");
        }
    }

    #[test]
    fn a_duplicate_key_anywhere_is_inconsistent() {
        let text = String::from_utf8_lossy(LINE).into_owned();
        let top = text.replacen('{', r#"{"verdict":"equal","#, 1);
        assert_eq!(check(top.as_bytes(), &identity()), Err(Check::DuplicateKey));
        let nested = text.replacen(r#""counts":{"#, r#""counts":{"comments":300,"#, 1);
        assert_ne!(nested, text);
        assert_eq!(
            check(nested.as_bytes(), &identity()),
            Err(Check::DuplicateKey)
        );
    }

    #[test]
    fn a_stage_must_be_one_of_the_ten_and_say_what_it_can() {
        let cases: [fn(&mut Value); 6] = [
            |v| v["replay"]["graph"] = json!("tie"),
            |v| v["no_port"]["links"] = json!("measured"),
            |v| v["chain"]["map"] = json!("differs"),
            |v| v["chain"]["map"] = json!("agrees"),
            |v| v["chain"]["extra"] = json!("equal"),
            |v| {
                if let Some(o) = v["replay"].as_object_mut() {
                    o.remove("topics");
                }
            },
        ];
        for edit in cases {
            assert_eq!(check(&with(edit), &identity()), Err(Check::Stages));
        }
    }

    #[test]
    fn a_reason_must_be_there_for_each_stage_not_compared_and_be_a_fixed_word() {
        let nc = |v: &mut Value| {
            v["chain"]["layers"] = json!("not_compared");
            v["chain_identical"]["layers"] = json!(null);
            v["measured"] = json!(1);
            v["verdict"] = json!("not_compared");
        };
        let line = with(|v| {
            nc(v);
            v["reasons"] = json!({"layers": "tree_count_unrecorded"});
        });
        assert_eq!(check(&line, &identity()), Ok("not_compared".to_owned()));
        for reasons in [
            json!({}),
            json!({"layers": "the run was odd"}),
            json!({"layers": "layout_too_small"}),
            json!({"layers": "tree_count_unrecorded", "map": "time_limit"}),
            json!({"layers": 3}),
        ] {
            let line = with(|v| {
                nc(v);
                v["reasons"] = reasons.clone();
            });
            assert_eq!(check(&line, &identity()), Err(Check::Reasons), "{reasons}");
        }
        let line = with(|v| {
            v["chain"]["map"] = json!("rust_declined");
            v["chain_identical"]["map"] = json!(null);
            v["measured"] = json!(1);
            v["verdict"] = json!("rust_declined");
            v["reasons"] = json!({"map": "layout_too_small"});
        });
        assert_eq!(check(&line, &identity()), Ok("rust_declined".to_owned()));
    }

    #[test]
    fn only_one_line_of_the_bound_is_accepted() {
        let text = String::from_utf8_lossy(LINE).into_owned();
        let trimmed = text.trim_end().to_owned();
        assert_eq!(
            check(trimmed.as_bytes(), &identity()),
            Err(Check::NotOneLine)
        );
        let twice = format!("{text}{text}");
        assert_eq!(check(twice.as_bytes(), &identity()), Err(Check::NotOneLine));
        let long = format!("{}{}\n", trimmed, " ".repeat(MAX_LINE_BYTES));
        assert_eq!(check(long.as_bytes(), &identity()), Err(Check::NotOneLine));
        assert_eq!(check(b"\n", &identity()), Err(Check::NotJson));
        assert_eq!(check(b"[]\n", &identity()), Err(Check::NotObject));
        let other = with(|v| v["schema"] = json!("polis-topic-compare.observation/1"));
        assert_eq!(check(&other, &identity()), Err(Check::Schema));
        let extra = with(|v| v["note"] = json!("x"));
        assert_eq!(check(&extra, &identity()), Err(Check::Keys));
    }
}
