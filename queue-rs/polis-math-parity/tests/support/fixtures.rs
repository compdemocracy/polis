//! The fixtures under `tests/fixtures/`, read at run time from inside this
//! crate (`CARGO_MANIFEST_DIR`), never by `include_str!` across crates or
//! out of queue-rs: a recording changes no compiled code, and nothing outside
//! the crate is reached at compile time.

use std::path::{Path, PathBuf};

/// This crate's `tests/fixtures/`.
pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

/// The bytes of a fixture, by its path under `tests/fixtures/`; kept for the
/// test binary's life (a test keeps what it reads in a `LazyLock`).
pub fn bytes(relative: &str) -> &'static [u8] {
    bytes_of(&fixtures().join(relative))
}

#[allow(clippy::disallowed_methods)]
fn bytes_of(path: &Path) -> &'static [u8] {
    Box::leak(
        std::fs::read(path)
            .unwrap_or_else(|e| panic!("polis-math-parity: {}: {e}", path.display()))
            .into_boxed_slice(),
    )
}

/// The text of a fixture, by its path under `tests/fixtures/` (UTF-8),
/// refused unless its SHA-256 is the one its folder's `SHA256SUMS` lists.
pub fn text(relative: &str) -> &'static str {
    let bytes = bytes(relative);
    let (folder, name) = relative.rsplit_once('/').unwrap_or(("", relative));
    let sums = std::str::from_utf8(bytes_of(&fixtures().join(folder).join("SHA256SUMS")))
        .unwrap_or_else(|e| panic!("polis-math-parity: {folder}/SHA256SUMS: not UTF-8: {e}"));
    let listed = sums
        .lines()
        .find_map(|l| {
            l.split_once("  ")
                .filter(|(_, n)| *n == name)
                .map(|(d, _)| d)
        })
        .unwrap_or_else(|| panic!("polis-math-parity: {relative}: not listed in SHA256SUMS"));
    assert_eq!(
        polis_math_parity::sha256_hex(bytes),
        listed,
        "polis-math-parity: {relative}: not the copy SHA256SUMS lists"
    );
    std::str::from_utf8(bytes)
        .unwrap_or_else(|e| panic!("polis-math-parity: {relative}: not UTF-8: {e}"))
}
