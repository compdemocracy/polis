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
    println!("cargo::rerun-if-env-changed=POLIS_VERSION");
    println!("cargo::rerun-if-env-changed=POLIS_VERSION_FILE");
    let repo_version = here.join("../../VERSION");
    println!("cargo::rerun-if-changed={}", repo_version.display());
    let env_file = std::env::var("POLIS_VERSION_FILE")
        .ok()
        .filter(|v| !v.trim().is_empty());
    if let Some(ref f) = env_file {
        println!("cargo::rerun-if-changed={f}");
    }
    let (source_name, raw_version) = match std::env::var("POLIS_VERSION") {
        Ok(v) if !v.trim().is_empty() => ("POLIS_VERSION".to_owned(), v),
        _ => match env_file
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .filter(|v| !v.trim().is_empty())
        {
            Some(v) => (env_file.unwrap_or_else(|| "POLIS_VERSION_FILE".into()), v),
            None => match std::fs::read_to_string(&repo_version)
                .ok()
                .filter(|v| !v.trim().is_empty())
            {
                Some(v) => (repo_version.display().to_string(), v),
                None => {
                    return Err(
                        "polis-math-routing requires release version metadata: pass --build-arg POLIS_VERSION=$(cat VERSION) or build inside a checkout containing VERSION"
                            .into(),
                    );
                }
            },
        },
    };
    let release_rank = parse_release_rank(&raw_version).ok_or_else(|| {
        format!(
            "invalid release version {:?} from {source_name}: expected <major.minor.patch>",
            raw_version.trim()
        )
    })?;
    println!("cargo::rustc-env=POLIS_MATH_ROUTING_RELEASE_RANK={release_rank}");
    Ok(())
}

fn parse_release_rank(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().split('-').next()?;
    let mut parts = trimmed.split('.');
    let major: i64 = parts.next()?.parse().ok()?;
    let minor: i64 = parts.next()?.parse().ok()?;
    let patch: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || major < 0
        || !(0..1000).contains(&minor)
        || !(0..1000).contains(&patch)
    {
        return None;
    }
    major
        .checked_mul(1_000_000)?
        .checked_add(minor.checked_mul(1_000)?)?
        .checked_add(patch)
        .filter(|r| *r >= 1)
}
