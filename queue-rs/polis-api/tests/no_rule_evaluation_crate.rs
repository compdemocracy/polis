//! polis-api draws from stored weights and never computes them: the crates
//! that evaluate a routing rule (the routing equation crate and the routing
//! plan crate) must not be anywhere in its dependency tree, of any kind. A dependency that
//! is absent cannot be switched on. This walks the workspace's Cargo.lock from
//! polis-api and fails on either name. (ci/local/polis-api.sh makes the same
//! check with cargo tree, and a source scan for the two names.)

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

// Written in two parts so that this file does not itself name the crates the
// source scan in ci/local/polis-api.sh refuses.
const REFUSED: [&str; 2] = [
    concat!("polis-routing-", "equation"),
    concat!("polis-routing-", "plan"),
];

/// Each package in the lockfile, by name, with the names it depends on.
fn lock_graph(lock: &str) -> BTreeMap<String, Vec<String>> {
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for block in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut deps = Vec::new();
        let mut in_deps = false;
        for line in block.lines() {
            let line = line.trim();
            if let Some(n) = line.strip_prefix("name = ") {
                name = Some(n.trim_matches('"').to_string());
            } else if line.starts_with("dependencies = [") {
                in_deps = true;
            } else if in_deps && line.starts_with(']') {
                in_deps = false;
            } else if in_deps {
                // "name", or "name version" when two versions are locked.
                let dep = line.trim_end_matches(',').trim_matches('"');
                if let Some(dep) = dep.split_whitespace().next() {
                    deps.push(dep.to_string());
                }
            }
        }
        if let Some(name) = name {
            graph.entry(name).or_default().extend(deps);
        }
    }
    graph
}

fn reachable(graph: &BTreeMap<String, Vec<String>>, from: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![from.to_string()];
    while let Some(next) = stack.pop() {
        if seen.insert(next.clone()) {
            for dep in graph.get(&next).into_iter().flatten() {
                stack.push(dep.clone());
            }
        }
    }
    seen
}

#[test]
fn polis_api_dependency_tree_has_no_rule_evaluation_crate() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.lock");
    let lock = std::fs::read_to_string(path).unwrap();
    let graph = lock_graph(&lock);
    assert!(
        graph.contains_key("polis-api"),
        "polis-api is not in {path}"
    );
    let tree = reachable(&graph, "polis-api");
    assert!(
        tree.contains("polis-routing-draw"),
        "polis-api no longer reaches the draw crate; this test would pass vacuously"
    );
    for refused in REFUSED {
        assert!(
            !tree.contains(refused),
            "polis-api's dependency tree contains {refused}, which computes weights"
        );
    }
}

#[test]
fn the_lockfile_walk_finds_a_refused_crate_when_one_is_there() {
    let lock = "[[package]]\nname = \"polis-api\"\ndependencies = [\n \"bridge\",\n]\n\n[[package]]\nname = \"bridge\"\ndependencies = [\n \"refused 0.1.0\",\n]\n\n[[package]]\nname = \"refused\"\n";
    let tree = reachable(&lock_graph(lock), "polis-api");
    assert!(tree.contains("refused"));
}
