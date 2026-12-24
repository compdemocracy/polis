//! The checked-in generated cases (tests/fixtures/generated/) are exactly
//! what the generator makes: every short shape of the catalogue at the
//! default seed, byte for byte, with the SHA-256 the folder's SHA256SUMS
//! lists. The files were made on one machine; this test makes them again on
//! whichever machine runs it, so the same seed is shown to give the same
//! bytes on both. To make them again after a change of the generator (a new
//! GENERATOR_VERSION), see the crate's README. The files are read at run
//! time from inside the crate, never compiled in.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeMap;
use std::sync::LazyLock;

use support::fixtures::{bytes, text};

use polis_math_parity::case::{Case, Tier};
use polis_math_parity::generate::{DEFAULT_SEED, catalogue, regenerate};
use polis_math_parity::sha256_hex;

macro_rules! fixture {
    ($id:literal) => {
        ($id, text(concat!("generated/", $id, ".json")))
    };
}

/// Each checked-in case's id and text, read through the fixture reader
/// (which refuses a file whose SHA-256 is not its SHA256SUMS line).
static FILES: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
    vec![
        fixture!("generated-zero-votes"),
        fixture!("generated-one-participant"),
        fixture!("generated-one-comment"),
        fixture!("generated-one-participant-one-comment"),
        fixture!("generated-all-passes"),
        fixture!("generated-constant-column"),
        fixture!("generated-voted-on-everything"),
        fixture!("generated-everyone-on-everything"),
        fixture!("generated-ties-everywhere"),
        fixture!("generated-moderated-out"),
        fixture!("generated-all-moderated-out"),
        fixture!("generated-moderated-out-and-back-in"),
        fixture!("generated-meta-comments"),
        fixture!("generated-revotes"),
        fixture!("generated-equal-time-opposite-votes"),
        fixture!("generated-out-of-order-commits"),
        fixture!("generated-few-comments-few-participants"),
        fixture!("generated-very-sparse"),
        fixture!("generated-very-dense"),
    ]
});

/// The folder's SHA256SUMS, read as it is (not through the checked reader,
/// which reads it to check the others).
static SUMS: LazyLock<&str> =
    LazyLock::new(|| std::str::from_utf8(bytes("generated/SHA256SUMS")).unwrap());

#[test]
fn the_checked_in_cases_are_the_short_catalogue_at_the_default_seed() {
    let short: Vec<String> = catalogue(DEFAULT_SEED)
        .into_iter()
        .filter(|spec| spec.tier() == Tier::Short)
        .map(|spec| spec.id())
        .collect();
    let checked_in: Vec<String> = FILES.iter().map(|(id, _)| (*id).to_owned()).collect();
    assert_eq!(checked_in, short);
}

#[test]
fn every_checked_in_case_is_made_again_byte_for_byte() {
    for spec in catalogue(DEFAULT_SEED)
        .into_iter()
        .filter(|spec| spec.tier() == Tier::Short)
    {
        let (_, text) = FILES
            .iter()
            .find(|(id, _)| *id == spec.id())
            .expect("a checked-in file for every short shape");
        let made = spec.generate().unwrap().to_json().unwrap();
        assert_eq!(
            sha256_hex(made.as_bytes()),
            sha256_hex(text.as_bytes()),
            "{}",
            spec.id()
        );
        assert_eq!(&made, text, "{}", spec.id());
        // And from the file's own source, as a reader that has only the file
        // would make it again.
        let loaded = Case::from_json(text.as_bytes()).unwrap();
        assert_eq!(regenerate(&loaded.case).unwrap().to_json().unwrap(), *text);
    }
}

#[test]
fn the_sums_are_the_files_sha256() {
    let listed: BTreeMap<&str, &str> = SUMS
        .lines()
        .map(|line| {
            let (digest, name) = line.split_once("  ").unwrap();
            (name, digest)
        })
        .collect();
    assert_eq!(listed.len(), FILES.len());
    for (id, text) in FILES.iter() {
        let name = format!("{id}.json");
        assert_eq!(
            listed.get(name.as_str()).copied(),
            Some(sha256_hex(text.as_bytes()).as_str()),
            "{name}"
        );
    }
}
