//! The Flow strip of the native build against Metro's Babel (`@babel/plugin-transform-flow-strip-types` with the Flow
//! parser of `@react-native/babel-preset`): for every Flow file of React Native's `Libraries/`, the same import and
//! export-from sources stay, in the same order. A source that the strip drops and Babel keeps is a module that does not
//! run in the native bundle; one that it keeps and Babel drops is a module too many.
//!
//! The reference is `tests/fixture-flow-strip-expected/sources.txt`, made by `tools/regenerate-flow-strip-expected.mjs`
//! (Node; a developer runs it, never a test). Each difference that SWC cannot avoid is a named line of
//! `allowed-differences.txt` with its reason. The test needs the example's `node_modules` and the uniwind fixture's
//! (`pnpm install --frozen-lockfile` in `example/` and in `crates/ferrobase-build/tests/fixture-uniwind/`).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const RERUN: &str = "run `node tools/regenerate-flow-strip-expected.mjs`";

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn expected(file: &str) -> String {
    let path = manifest_dir().join("tests/fixture-flow-strip-expected").join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}; {RERUN}", path.display()))
}

fn react_native() -> PathBuf {
    let dir = manifest_dir().join("../../example/node_modules/react-native");
    assert!(dir.is_dir(), "{} is missing: run `pnpm install --frozen-lockfile` in example/", dir.display());
    dir
}

fn fixture_modules() -> PathBuf {
    let dir = manifest_dir().join("tests/fixture-uniwind/node_modules");
    assert!(
        dir.join("@react-native/babel-preset").is_dir(),
        "{} has no @react-native/babel-preset: run `pnpm install --frozen-lockfile` in crates/ferrobase-build/tests/fixture-uniwind/",
        dir.display()
    );
    dir
}

fn version(dir: &Path) -> serde_json::Value {
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
    manifest["version"].clone()
}

/// The tool's rule: every `.js` file below `Libraries/`, outside `__tests__`, `__mocks__` and `__flowtests__`, sorted.
fn sample() -> Vec<String> {
    let root = react_native();
    let skipped = ["__tests__", "__mocks__", "__flowtests__"];
    let mut files: Vec<String> = walkdir::WalkDir::new(root.join("Libraries"))
        .into_iter()
        .filter_entry(|e| !(e.file_type().is_dir() && skipped.iter().any(|s| e.file_name() == *s)))
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file() && e.file_name().to_string_lossy().ends_with(".js"))
        .map(|e| e.path().strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    files.sort();
    files
}

/// `sources.txt`: each file with its sources, in the file's order.
fn reference() -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in expected("sources.txt").lines().filter(|l| !l.is_empty()) {
        if let Some(file) = line.strip_prefix("== ") {
            out.push((file.to_string(), Vec::new()));
        } else {
            out.last_mut().expect("sources.txt starts with a file line").1.push(line.to_string());
        }
    }
    out
}

/// `allowed-differences.txt`: `<file>: <reason>` lines; `#` starts a comment.
fn allowed() -> BTreeMap<String, String> {
    expected("allowed-differences.txt")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (file, reason) = l.split_once(": ").expect("a line is `<file>: <reason>`");
            (file.to_string(), reason.to_string())
        })
        .collect()
}

#[test]
fn versions_json_is_the_installed_set() {
    let versions: serde_json::Value = serde_json::from_str(&expected("versions.json")).unwrap();
    let modules = fixture_modules();
    for name in ["@babel/core", "@babel/plugin-transform-flow-strip-types", "flow-parser", "@react-native/babel-preset"] {
        assert_eq!(versions["tools"][name], version(&modules.join(name)), "{name}: {RERUN}");
    }
    assert_eq!(versions["react-native"], version(&react_native()), "react-native: {RERUN}");
}

#[test]
fn the_sample_is_the_tools_rule_and_holds_scroll_view() {
    let files = sample();
    let listed: Vec<String> = reference().into_iter().map(|(file, _)| file).collect();
    assert_eq!(listed, files, "{RERUN}");
    assert!(files.len() >= 150, "{} files", files.len());
    assert!(files.iter().any(|f| f == "Libraries/Components/ScrollView/ScrollView.js"));
}

#[test]
fn the_strip_keeps_the_sources_that_babel_keeps() {
    let allowed = allowed();
    let root = react_native();
    let mut differences = Vec::new();
    let mut allowed_but_equal = Vec::new();
    let reference = reference();
    for (file, babel) in &reference {
        let code = std::fs::read_to_string(root.join(file)).unwrap();
        let ours = ferrobase_build::flow_strip_sources_for_tests(&format!("node_modules/react-native/{file}"), &code)
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        match (allowed.contains_key(file), &ours == babel) {
            (false, false) => differences.push(format!("{file}\n  babel: {babel:?}\n  strip: {ours:?}")),
            (true, true) => allowed_but_equal.push(file.clone()),
            _ => {}
        }
    }
    assert!(differences.is_empty(), "{} of {} files differ:\n{}", differences.len(), reference.len(), differences.join("\n"));
    assert!(allowed_but_equal.is_empty(), "allowed-differences.txt names files that no longer differ: {allowed_but_equal:?}");
    let unknown: Vec<&String> = allowed.keys().filter(|f| !reference.iter().any(|(file, _)| file == *f)).collect();
    assert!(unknown.is_empty(), "allowed-differences.txt names files outside the sample: {unknown:?}");
}
