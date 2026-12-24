//! The fixtures under `tests/fixtures/`, read at run time from inside this
//! crate (`CARGO_MANIFEST_DIR`), never by `include_str!` across crates or
//! out of queue-rs: a recording changes no compiled code, and nothing outside
//! the crate is reached at compile time.

use std::path::PathBuf;

/// This crate's `tests/fixtures/`.
pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

/// The bytes of a fixture, by its path under `tests/fixtures/`; kept for the
/// test binary's life (a test keeps what it reads in a `LazyLock`).
#[allow(clippy::disallowed_methods)]
pub fn bytes(relative: &str) -> &'static [u8] {
    let path = fixtures().join(relative);
    Box::leak(
        std::fs::read(&path)
            .unwrap_or_else(|e| panic!("polis-math-outputs: {}: {e}", path.display()))
            .into_boxed_slice(),
    )
}

/// The text of a fixture, by its path under `tests/fixtures/` (UTF-8).
pub fn text(relative: &str) -> &'static str {
    std::str::from_utf8(bytes(relative))
        .unwrap_or_else(|e| panic!("polis-math-outputs: {relative}: not UTF-8: {e}"))
}
