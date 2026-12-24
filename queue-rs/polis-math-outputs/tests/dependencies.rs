//! The crate's own manifest names exactly the dependencies it is allowed.

const MANIFEST: &str = include_str!("../Cargo.toml");

/// Every dependency named in a dependency table, with its table.
fn dependencies(manifest: &str) -> Vec<(String, String)> {
    let mut table = String::new();
    let mut out = Vec::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            table = name.trim().to_owned();
            // A table per dependency, such as [dependencies.serde].
            for kind in ["dependencies.", "dev-dependencies.", "build-dependencies."] {
                if let Some(dep) = table.strip_prefix(kind) {
                    out.push((kind.trim_end_matches('.').to_owned(), dep.to_owned()));
                }
            }
            continue;
        }
        let is_dependency_table = table.ends_with("dependencies");
        if is_dependency_table && let Some((name, _)) = line.split_once('=') {
            out.push((table.clone(), name.trim().trim_matches('"').to_owned()));
        }
    }
    out
}

#[test]
fn crate_dependencies_are_the_allowed_list() {
    let found = dependencies(MANIFEST);
    assert_eq!(
        found,
        vec![
            ("dependencies".to_owned(), "polis-pca-kmeans".to_owned()),
            ("dependencies".to_owned(), "serde".to_owned()),
            ("dependencies".to_owned(), "serde_json".to_owned()),
        ],
        "the crate may depend on polis-pca-kmeans, serde and serde_json only (no ported routine, and no dev, build or target dependencies)"
    );
    for table in MANIFEST.lines().filter(|l| l.trim_start().starts_with('[')) {
        assert!(!table.contains("target."), "target-specific table: {table}");
        assert!(!table.contains("features"), "a feature table: {table}");
    }
}

/// polis-pca-kmeans is the one path dependency, and it is the crate beside
/// this one in the workspace: the images that build the workspace copy
/// nothing from outside it.
#[test]
fn the_one_path_dependency_is_inside_the_workspace() {
    let paths: Vec<&str> = MANIFEST
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && l.contains("path =") && !l.starts_with("path ="))
        .collect();
    assert_eq!(
        paths,
        vec![r#"polis-pca-kmeans = { path = "../polis-pca-kmeans" }"#]
    );
}

/// serde_json is declared with `float_roundtrip`, so that numbers read back
/// from JSON (a stored document's floats) are the same bits that were
/// written.
#[test]
fn serde_json_reads_numbers_back_exactly() {
    let declared: Vec<&str> = MANIFEST
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("serde_json"))
        .collect();
    assert_eq!(
        declared,
        vec![r#"serde_json = { version = "1", features = ["float_roundtrip"] }"#]
    );
}

#[test]
fn the_dependency_reader_sees_what_it_must_refuse() {
    let bad = "[package]\nname = \"x\"\n[dependencies]\nserde = \"1\"\npostgres = \"0.19\"\n[dev-dependencies]\ntokio = \"1\"\n[target.'cfg(unix)'.dependencies]\nrayon = \"1\"\n[build-dependencies.hyper]\nversion = \"1\"\n";
    let names: Vec<String> = dependencies(bad).into_iter().map(|(_, n)| n).collect();
    for name in ["postgres", "tokio", "rayon", "hyper"] {
        assert!(names.iter().any(|n| n == name), "{name} was not seen");
    }
}
