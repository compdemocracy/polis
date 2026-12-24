//! The runner has no database access at all: no database client is in what
//! it is built from, its source names no connection string, socket or
//! database, and the one place it reads its environment reads only the
//! runtime's own variables. (The container tests also run it with database
//! connection strings set and show that neither the runtime's command line
//! nor the program sees them.)

use polis_topic_probe_runner::run::PASSED_TO_RUNTIME;

const MANIFEST: &str = include_str!("../Cargo.toml");
const LOCKFILE: &str = include_str!("../../Cargo.lock");
const SOURCES: [(&str, &str); 10] = [
    ("main.rs", include_str!("../src/main.rs")),
    ("lib.rs", include_str!("../src/lib.rs")),
    ("interrupt.rs", include_str!("../src/interrupt.rs")),
    ("isolation.rs", include_str!("../src/isolation.rs")),
    ("line.rs", include_str!("../src/line.rs")),
    ("output.rs", include_str!("../src/output.rs")),
    ("request.rs", include_str!("../src/request.rs")),
    ("run.rs", include_str!("../src/run.rs")),
    ("scratch.rs", include_str!("../src/scratch.rs")),
    ("strict.rs", include_str!("../src/strict.rs")),
];

/// The package's dependencies as the manifest names them.
fn dependencies(table: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut inside = false;
    for line in MANIFEST.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == table;
        } else if inside
            && !line.is_empty()
            && !line.starts_with('#')
            && let Some((name, _)) = line.split_once('=')
        {
            names.push(name.trim().to_owned());
        }
    }
    names
}

#[test]
fn its_only_dependencies_are_serde_and_serde_json() {
    assert_eq!(dependencies("[dependencies]"), ["serde", "serde_json"]);
    assert!(dependencies("[dev-dependencies]").is_empty());
    assert!(dependencies("[build-dependencies]").is_empty());
    assert!(!MANIFEST.contains("[features]"));
    assert!(!MANIFEST.contains("build ="));
    // The lockfile's entry for the package: the same two, so nothing else is
    // compiled into it.
    let entry = LOCKFILE
        .split("[[package]]")
        .find(|p| p.contains("name = \"polis-topic-probe-runner\""));
    let Some(entry) = entry else {
        panic!("no lockfile entry for the package");
    };
    assert!(
        entry.contains("dependencies = [\n \"serde\",\n \"serde_json\",\n]"),
        "{entry}"
    );
}

#[test]
fn its_source_names_no_database_connection_string_or_socket() {
    for (file, source) in SOURCES {
        for word in [
            "postgres",
            "Postgres",
            "DATABASE",
            "_URL",
            "PGHOST",
            "PGPASSWORD",
            "TcpStream",
            "UdpSocket",
            "UnixStream",
            "std::net",
            "env::var(",
            "env::vars",
        ] {
            assert!(!source.contains(word), "{file} names {word}");
        }
    }
    // The environment is read in one place: the runtime's own variables.
    let readers: Vec<&str> = SOURCES
        .iter()
        .filter(|(_, s)| s.contains("env::var_os"))
        .map(|(f, _)| *f)
        .collect();
    assert_eq!(readers, ["run.rs"]);
    for name in PASSED_TO_RUNTIME {
        assert!(
            name == "HOME"
                || name == "PATH"
                || name == "XDG_RUNTIME_DIR"
                || name.starts_with("DOCKER_"),
            "{name}"
        );
    }
}
