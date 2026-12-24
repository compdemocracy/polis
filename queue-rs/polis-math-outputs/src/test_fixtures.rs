//! The fixtures under `tests/fixtures/`, for this crate's unit tests, read
//! at run time from inside the crate (`CARGO_MANIFEST_DIR`), never by
//! `include_str!`. The one file under src/ the source scan lets read a file
//! (ci/local/polis-math-outputs.sh); compiled into tests only.

use std::path::PathBuf;

/// The text of a fixture, by its path under `tests/fixtures/`.
#[allow(clippy::disallowed_methods)]
pub fn text(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lowercase hex SHA-256 of `data` (the tests' own SHA-256, so that the
/// unit tests need no dependency).
pub use sha256::sha256_hex;

#[allow(clippy::unwrap_used)]
#[path = "../tests/support/sha256.rs"]
mod sha256;
