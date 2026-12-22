//! The router is outside the core (plan 9-2, ruling 2): no other crate depends on it, it does not depend on the crate
//! `ferrobase` (directly or through another crate), and no source of another crate names it.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};

use crate::common::private_dir;

/// The name of the router crate.
const ROUTER: &str = "ferrobase-router";

/// The name of the core crate.
const CORE: &str = "ferrobase";

/// The root of the workspace.
fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

/// The output of `cargo metadata --no-deps`: the members of the workspace (`crates/*`) with their declared
/// dependencies. A package of a registry cannot depend on a crate of this workspace, so the graph holds each path
/// between the members. Limit: a path package outside the members (`vendor/*`, `third-party/*`, the `[patch]`
/// packages) is not in the list, so a path to the router or the core through such a package is not seen; today none
/// of them depends on a member.
fn metadata() -> Value {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline", "--manifest-path"])
        .arg(workspace().join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(output.status.success(), "cargo metadata failed: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The dependencies of each package of the workspace, by name: the name of the dependency, and true for a dev
/// dependency.
fn packages(metadata: &Value) -> BTreeMap<String, Vec<(String, bool)>> {
    metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| {
            let deps = package["dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|dep| (dep["name"].as_str().unwrap().to_string(), dep["kind"].as_str() == Some("dev")))
                .collect();
            (package["name"].as_str().unwrap().to_string(), deps)
        })
        .collect()
}

/// The problems of the graph: each other package that depends on the router (in any kind), and the core in the
/// dependencies of the router (its own dependencies of each kind, and the normal and build dependencies below them).
fn graph_problems(metadata: &Value) -> Vec<String> {
    let packages = packages(metadata);
    assert!(packages.contains_key(ROUTER) && packages.contains_key(CORE), "the metadata has no router or no core");
    let mut problems = Vec::new();
    for (name, deps) in &packages {
        if name != ROUTER && deps.iter().any(|(dep, _)| dep == ROUTER) {
            problems.push(format!("{name} depends on {ROUTER}"));
        }
    }
    let mut seen = BTreeSet::new();
    let mut next: Vec<String> = packages[ROUTER].iter().map(|(dep, _)| dep.clone()).collect();
    while let Some(name) = next.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if name == CORE {
            problems.push(format!("{ROUTER} depends on {CORE}"));
        }
        if let Some(deps) = packages.get(&name) {
            next.extend(deps.iter().filter(|(_, dev)| !dev).map(|(dep, _)| dep.clone()));
        }
    }
    problems
}

/// Adds a normal dependency on the package `to` to the package `from`, in a copy of the metadata.
fn plant(metadata: &Value, from: &str, to: &str) -> Value {
    let mut copy = metadata.clone();
    let package = copy["packages"].as_array_mut().unwrap().iter_mut().find(|package| package["name"] == from).unwrap();
    package["dependencies"].as_array_mut().unwrap().push(json!({ "name": to, "kind": null }));
    copy
}

#[test]
fn no_crate_depends_on_the_router() {
    let metadata = metadata();
    assert_eq!(graph_problems(&metadata), Vec::<String>::new());
    // The twins: a planted dependency in a copy of the graph is found, in each direction and through another crate.
    assert_eq!(graph_problems(&plant(&metadata, "ferrobase-sync", ROUTER)), ["ferrobase-sync depends on ferrobase-router"]);
    assert_eq!(graph_problems(&plant(&metadata, ROUTER, CORE)), ["ferrobase-router depends on ferrobase"]);
    assert_eq!(graph_problems(&plant(&metadata, "ferrobase-shard-protocol", CORE)), ["ferrobase-router depends on ferrobase"]);
}

/// The source files `crates/*/src/**/*.rs` of each crate other than the router that name the router, below `root`.
fn naming_files(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.map(Result::unwrap) {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(&path, root, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                if text.contains("ferrobase_router") || text.contains("ferrobase-router") {
                    found.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut found = Vec::new();
    for krate in std::fs::read_dir(root.join("crates")).unwrap().map(Result::unwrap) {
        if krate.file_name() != ROUTER {
            walk(&krate.path().join("src"), root, &mut found);
        }
    }
    found.sort();
    found
}

#[test]
fn no_core_source_names_the_router() {
    let root = workspace();
    let crates = std::fs::read_dir(root.join("crates")).unwrap().count();
    assert!(crates > 10, "the scan found {crates} crates below {}", root.display());
    assert_eq!(naming_files(&root), Vec::<String>::new());
    // The twin: a scratch tree with a planted name in two other crates; the router's own source is not a finding.
    let scratch = private_dir();
    let write = |path: &str, text: &str| {
        let path = scratch.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("crates/a/src/lib.rs", "use ferrobase_router::settings;\n");
    write("crates/b/src/deep/mod.rs", "// see the crate ferrobase-router\n");
    write("crates/c/src/lib.rs", "use ferrobase_shard_protocol::is_org_name;\n");
    write("crates/ferrobase-router/src/lib.rs", "//! ferrobase_router\n");
    assert_eq!(naming_files(scratch.path()), ["crates/a/src/lib.rs", "crates/b/src/deep/mod.rs"]);
}
