//! `DEPENDENCIES` names the resolved version of each package that this crate's output can depend on: the closure of
//! the crate's dependencies in `Cargo.lock` (the vendored compiler and its `indexmap`, `rustc-hash`, `smallvec`,
//! `lazy-regex`, …, and the Oxc parser and printer). A cache key holds it, so a `cargo update` that changes one of them
//! is another key. The build script reads `Cargo.lock` on each change of it, so the list cannot differ from the lock.
use std::collections::BTreeSet;

/// The `name version` of each package of the workspace's `Cargo.lock`.
fn lock_packages() -> BTreeSet<String> {
    let lock = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let text = std::fs::read_to_string(&lock).unwrap_or_else(|e| panic!("{}: {e}", lock.display()));
    let mut found = BTreeSet::new();
    for block in text.split("[[package]]").skip(1) {
        let field =
            |key: &str| block.lines().find_map(|line| line.strip_prefix(&format!("{key} = \""))?.strip_suffix('"').map(String::from));
        if let (Some(name), Some(version)) = (field("name"), field("version")) {
            found.insert(format!("{name} {version}"));
        }
    }
    found
}

#[test]
fn the_dependencies_are_the_resolved_versions_of_the_lock() {
    let listed: Vec<&str> = ferrobase_react_compiler::DEPENDENCIES.lines().collect();
    let lock = lock_packages();
    assert!(listed.windows(2).all(|pair| pair[0] < pair[1]), "the list is not sorted or has a line two times");
    for line in &listed {
        assert!(lock.contains(*line), "{line} is not a package of Cargo.lock");
    }
    for name in ["oxc_react_compiler", "indexmap", "rustc-hash", "smallvec", "lazy-regex", "cow-utils", "oxc_codegen", "oxc_parser"] {
        let in_lock: Vec<&String> = lock.iter().filter(|p| p.split(' ').next() == Some(name)).collect();
        assert!(!in_lock.is_empty(), "{name} is not in Cargo.lock");
        assert!(listed.iter().any(|line| line.split(' ').next() == Some(name)), "{name} ({in_lock:?}) is not in DEPENDENCIES");
    }
    // This crate itself is no dependency of its output.
    assert!(!listed.iter().any(|line| line.starts_with("ferrobase-react-compiler ")));
}
