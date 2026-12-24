//! The fixtures this crate keeps as copies of files elsewhere in the
//! repository equal their originals, byte for byte. The tests read the copies
//! at run time from inside the crate (never by `include_str!` across crates
//! or out of queue-rs); this test is what keeps a copy from drifting from the
//! file it was copied from.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

/// (the copy, under this crate's `tests/fixtures/`; the original, from the
/// repository root).
const COPIES: [(&str, &str); 7] = [
    (
        "vw/votes.csv",
        "queue-rs/polis-pca-kmeans/tests/fixtures/vw/votes.csv",
    ),
    (
        "recorded/vw-moderation.json",
        "queue-rs/polis-pca-kmeans/tests/fixtures/recorded/vw-moderation.json",
    ),
    (
        "recorded/vw-restart-production.json",
        "queue-rs/polis-pca-kmeans/tests/fixtures/recorded/vw-restart-production.json",
    ),
    (
        "real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
        "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
    ),
    (
        "real-data/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-comments.csv",
        "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-comments.csv",
    ),
    (
        "real-data/r6vbnhffkxbd7ifmfbdrd_math_blob.json",
        "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/r6vbnhffkxbd7ifmfbdrd_math_blob.json",
    ),
    (
        "empty-contract/pc-zerovote-01-empty.json",
        "delphi/scripts/schedules/pc-zerovote-01-empty.json",
    ),
];

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[allow(clippy::disallowed_methods)]
fn read(path: &PathBuf) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("polis-math-outputs: {}: {e}", path.display()))
}

#[test]
fn every_copy_equals_its_original() {
    let repository = crate_dir().join("../..");
    for (copy, original) in COPIES {
        let copied = read(&crate_dir().join("tests/fixtures").join(copy));
        let from = read(&repository.join(original));
        assert!(
            copied == from,
            "tests/fixtures/{copy} is not a byte-for-byte copy of {original}"
        );
    }
}
