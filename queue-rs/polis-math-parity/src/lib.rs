//! The math parity harness's first piece: the formats every later piece
//! reads and writes, and the one comparer every output is judged by.
//!
//! - [`case`]: one conversation's votes (with their declared sign), its
//!   comments' moderation and meta flags, the schedule of updates, the sign
//!   self-check and the tier. Format `polis-parity-case/1`.
//! - [`recording`]: what one engine computed for one named output at every
//!   update of one case, with the binding that says what made it. Format
//!   `polis-parity-recording/1`.
//! - [`rule`]: what "equal" means for each part of an output, addressed by
//!   path. Format `polis-parity-rules/1`.
//! - [`compare`]: two JSON values and a rule table in, a report out.
//! - [`generate`]: the hard conversation shapes as cases, from a seeded
//!   generator (the `parity-gen` binary prints them).
//! - [`document_verdict`]: Python's whole math document and the Rust's of
//!   the same update in; `identical`, `within_bounds`, `differs` or
//!   `not_compared` out, with the fixed facts and the largest difference of
//!   each numeric family.
//!
//! A pure library: no database, no network, no files, no clock, no threads.
//! Whoever runs it reads the files and hands this crate their bytes.
//! One package depends on it: the whole-document observer
//! (polis-math-observer), which no production image builds.

pub mod case;
pub mod compare;
pub mod document_verdict;
pub mod generate;
pub mod recording;
pub mod rule;

/// polis-contracts' vote module, the one place the vote signs are stated, as polis-pca-kmeans compiles it.
pub use polis_pca_kmeans::votes;

/// A lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Whether `text` is a SHA-256 as this crate writes one: 64 lowercase
/// hexadecimal digits.
pub fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| HEX.contains(&b))
}
