//! Writes `OUT_DIR/dependencies.txt`: the `name version` of each package in the closure of this crate's dependencies
//! in the workspace's `Cargo.lock` (the vendored compiler and each crate that it and the Oxc parser and printer use),
//! one on each line, sorted. `src/lib.rs` includes it as `DEPENDENCIES`, which a cache key holds: a `cargo update` that
//! changes a version (for example of `indexmap` or `rustc-hash`, which can change an iteration order and so the output)
//! is then another key. Cargo runs this script again when `Cargo.lock` changes, so the list is always the lock's.
//!
//! The closure follows each `dependencies` line of the lock, which holds the normal, build and dev dependencies of all
//! targets: the list can name more packages than the output uses, never fewer.
use std::collections::{BTreeMap, BTreeSet};

fn main() {
    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let lock = manifest_dir.join("../../Cargo.lock");
    println!("cargo::rerun-if-changed={}", lock.display());
    let text = std::fs::read_to_string(&lock).unwrap_or_else(|error| panic!("cannot read {}: {error}", lock.display()));
    // Each package: its name, its version and its dependency lines (`name` or `name version` or `name version (source)`).
    let mut packages: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();
    for block in text.split("[[package]]").skip(1) {
        let field =
            |key: &str| block.lines().find_map(|line| line.strip_prefix(&format!("{key} = \""))?.strip_suffix('"').map(String::from));
        let (Some(name), Some(version)) = (field("name"), field("version")) else { continue };
        let mut dependencies = Vec::new();
        let mut inside = false;
        for line in block.lines() {
            if line.starts_with("dependencies = [") {
                inside = true;
            } else if inside && line.starts_with(']') {
                inside = false;
            } else if inside && let Some(dependency) = line.trim().strip_prefix('"').and_then(|rest| rest.strip_suffix("\",")) {
                dependencies.push(dependency.to_string());
            }
        }
        packages.entry(name).or_default().push((version, dependencies));
    }
    let resolve = |line: &str| -> (String, String) {
        let mut parts = line.split(' ');
        let name = parts.next().unwrap_or_default().to_string();
        let versions = packages.get(&name).unwrap_or_else(|| panic!("Cargo.lock names {name}, which it does not hold"));
        let version = match parts.next() {
            Some(version) => version.to_string(),
            None if versions.len() == 1 => versions[0].0.clone(),
            None => panic!("Cargo.lock names {name} with no version, and holds {} versions of it", versions.len()),
        };
        (name, version)
    };
    let root = "ferrobase-react-compiler";
    let mut found: BTreeSet<(String, String)> = BTreeSet::new();
    let mut next: Vec<(String, String)> = vec![resolve(root)];
    while let Some((name, version)) = next.pop() {
        let Some((_, dependencies)) = packages.get(&name).and_then(|all| all.iter().find(|(v, _)| *v == version)) else {
            panic!("Cargo.lock has no package {name} {version}");
        };
        for dependency in dependencies {
            let resolved = resolve(dependency);
            if found.insert(resolved.clone()) {
                next.push(resolved);
            }
        }
    }
    found.retain(|(name, _)| name != root);
    let list: String = found.iter().map(|(name, version)| format!("{name} {version}\n")).collect();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("dependencies.txt");
    std::fs::write(&out, list).unwrap_or_else(|error| panic!("cannot write {}: {error}", out.display()));
}
