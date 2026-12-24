//! The fixtures this crate keeps as copies of files elsewhere in the
//! repository equal their originals, byte for byte. The tests read the copies
//! at run time from inside the crate (never by `include_str!` across crates
//! or out of queue-rs); this test is what keeps a copy from drifting from the
//! file it was copied from.
//!
//! An original under queue-rs is always compared. An original
//! elsewhere (under `delphi/` or `server/`) is compared whenever the
//! repository's folder of that name is there; when it is absent those
//! originals are named as not compared (the copies themselves are still held
//! to their `SHA256SUMS` by every read). A folder that is there with the
//! original missing fails.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

/// (the copy, under this crate's `tests/fixtures/`; the original, from the
/// repository root).
const COPIES: [(&str, &str); 28] = [
    (
        "real-data/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv",
        "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv",
    ),
    (
        "real-data/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-comments.csv",
        "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-comments.csv",
    ),
    (
        "real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
        "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
    ),
    (
        "real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-comments.csv",
        "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-comments.csv",
    ),
    (
        "chain/vw.json",
        "queue-rs/polis-pca-kmeans/tests/fixtures/kmeans/vw.json",
    ),
    (
        "chain/biodiversity.json",
        "queue-rs/polis-pca-kmeans/tests/fixtures/kmeans/biodiversity.json",
    ),
    (
        "from-rust-document/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
        "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
    ),
    (
        "from-rust-document/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv",
        "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv",
    ),
    (
        "from-rust-document/battery-vw-every-vote-56.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/battery-vw-every-vote-56.json",
    ),
    (
        "from-rust-document/battery-vw-single-cut.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/battery-vw-single-cut.json",
    ),
    (
        "from-rust-document/biodiversity-6.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/biodiversity-6.json",
    ),
    (
        "from-rust-document/one-base-cluster.csv",
        "queue-rs/polis-math-outputs/tests/fixtures/degenerate/one-base-cluster.csv",
    ),
    (
        "from-rust-document/one-base-cluster.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/one-base-cluster.json",
    ),
    (
        "from-rust-document/one-comment.csv",
        "queue-rs/polis-math-outputs/tests/fixtures/degenerate/one-comment.csv",
    ),
    (
        "from-rust-document/one-comment.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/one-comment.json",
    ),
    (
        "from-rust-document/one-participant.csv",
        "queue-rs/polis-math-outputs/tests/fixtures/degenerate/one-participant.csv",
    ),
    (
        "from-rust-document/one-participant.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/one-participant.json",
    ),
    (
        "from-rust-document/pc-zerovote-01-empty.json",
        "delphi/scripts/schedules/pc-zerovote-01-empty.json",
    ),
    (
        "from-rust-document/two-base-clusters.csv",
        "queue-rs/polis-math-outputs/tests/fixtures/degenerate/two-base-clusters.csv",
    ),
    (
        "from-rust-document/two-base-clusters.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/two-base-clusters.json",
    ),
    (
        "from-rust-document/vw-10.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/vw-10.json",
    ),
    (
        "from-rust-document/vw-moderation-5.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/vw-moderation-5.json",
    ),
    (
        "from-rust-document/zero-then-two-base-clusters.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/zero-then-two-base-clusters.json",
    ),
    (
        "from-rust-document/zero-votes.csv",
        "queue-rs/polis-math-outputs/tests/fixtures/degenerate/zero-votes.csv",
    ),
    (
        "from-rust-document/zero-votes.json",
        "queue-rs/polis-math-outputs/tests/fixtures/document/zero-votes.json",
    ),
    (
        "vote-declaration/import-declared.csv",
        "server/__tests__/fixtures/vote-declaration/import-declared.csv",
    ),
    (
        "vote-declaration/import-mismatch-sign.csv",
        "server/__tests__/fixtures/vote-declaration/import-mismatch-sign.csv",
    ),
    (
        "vote-declaration/format.json",
        "server/__tests__/fixtures/vote-declaration/format.json",
    ),
];

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[allow(clippy::disallowed_methods)]
fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("polis-math-parity: {}: {e}", path.display()))
}

#[test]
fn every_copy_equals_its_original() {
    let repository = crate_dir().join("../..");
    let mut not_compared = Vec::new();
    for (copy, original) in COPIES {
        let top = original.split('/').next().unwrap();
        if top != "queue-rs" && !repository.join(top).is_dir() {
            not_compared.push(original);
            continue;
        }
        let from = repository.join(original);
        let copied = read(&crate_dir().join("tests/fixtures").join(copy));
        assert!(
            copied == read(&from),
            "tests/fixtures/{copy} is not a byte-for-byte copy of {original}"
        );
    }
    if !not_compared.is_empty() {
        println!(
            "copies: {} of {} originals are outside this copy of the repository and were not compared: {}",
            not_compared.len(),
            COPIES.len(),
            not_compared.join(", ")
        );
    }
}
