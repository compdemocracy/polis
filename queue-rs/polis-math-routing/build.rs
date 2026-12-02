//! Names this build's code identity as the environment value
//! `POLIS_MATH_ROUTING_CODE_DIGEST` (`crate::CODE_DIGEST`): SHA-256, as 64
//! lowercase hex, over the sources of the crates that decide what a routing
//! job computes. For this crate, `polis-routing-plan`,
//! `polis-routing-equation` and `polis-routing-draw`, in that order: the `Cargo.toml`, the build
//! script if there is one, and every file under `src/`, in the order of
//! their paths; each file as its path from the crate (with the crate's name
//! first), a zero byte, its length as eight little-endian bytes, then its
//! bytes. A change to any of them is a new code identity, and so a new chain
//! for every routing key at the next pass.
//!
//! This runs at build time only.
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const CRATES: [(&str, &str); 4] = [
    ("polis-math-routing", "."),
    ("polis-routing-plan", "../polis-routing-plan"),
    ("polis-routing-equation", "../polis-routing-equation"),
    ("polis-routing-draw", "../polis-routing-draw"),
];

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        // An editor's or a file manager's hidden file is no source.
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        {
            continue;
        }
        if path.is_dir() {
            files_under(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR")?);
    let mut hash = Sha256::new();
    for (name, rel) in CRATES {
        let root = here.join(rel);
        let mut files = Vec::new();
        for top in ["Cargo.toml", "build.rs"] {
            let path = root.join(top);
            println!("cargo::rerun-if-changed={}", path.display());
            if path.is_file() {
                files.push(path);
            }
        }
        let src = root.join("src");
        println!("cargo::rerun-if-changed={}", src.display());
        let mut sources = Vec::new();
        files_under(&src, &mut sources)?;
        let mut named: Vec<(String, PathBuf)> = Vec::new();
        for path in files.into_iter().chain(sources) {
            let relative = path.strip_prefix(&root)?;
            let parts: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            named.push((format!("{name}/{}", parts.join("/")), path));
        }
        named.sort();
        for (label, path) in named {
            let bytes = std::fs::read(&path)?;
            hash.update(label.as_bytes());
            hash.update([0u8]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(&bytes);
        }
    }
    let mut hex = String::with_capacity(64);
    for b in hash.finalize() {
        write!(hex, "{b:02x}")?;
    }
    println!("cargo::rustc-env=POLIS_MATH_ROUTING_CODE_DIGEST={hex}");
    Ok(())
}
