//! A general guard of the compiler's output: no compiled file reads or writes a name that no scope declares, unless
//! the source does too. An undeclared name in the output is a `ReferenceError` (or a write to a global) at run time
//! that the source does not have: the class of the port's catch-parameter defect (`catch_capture.rs`). The guard
//! runs over the reference corpus and the lab fixtures.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};
use oxc_allocator::Allocator;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

/// The reference corpus and the apps whose files the reference test reads, and the lab fixture of the build.
const ROOTS: [&str; 8] = [
    "crates/ferrobase-react-compiler/tests/corpus",
    "example/app",
    "example/lib",
    "e2e-native/fixture/app",
    "e2e-native/fixture/lib",
    "crates/ferrobase-build/tests/fixture-routes/app",
    "crates/ferrobase-build/tests/fixture-routes/lib",
    "crates/ferrobase-build/tests/fixture-react-compiler",
];

/// The globals of the language that the compiler writes itself: `Symbol.for("react.memo_cache_sentinel")` in a memo
/// slot, and `undefined` in the lowering of a default value. Each one is defined in every JavaScript engine.
const COMPILER_GLOBALS: [&str; 2] = ["Symbol", "undefined"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The `.ts`, `.tsx`, `.js` and `.jsx` files below `root`, with no `node_modules` directory.
fn files(root: &Path, found: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(root).unwrap_or_else(|e| panic!("{}: {e}", root.display())).flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != "node_modules" {
                files(&path, found);
            }
        } else if path.extension().is_some_and(|e| ["ts", "tsx", "js", "jsx"].iter().any(|x| e == *x)) {
            found.push(path);
        }
    }
}

/// The names that `code` uses and that no scope of it declares. A `.js` file is read with JSX, as the compile
/// below reads it.
fn unresolved(name: &str, code: &str) -> BTreeSet<String> {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(name).unwrap_or_default().with_jsx(true);
    let parsed = Parser::new(&allocator, code, source_type).parse();
    assert!(parsed.diagnostics.is_empty(), "{name}: {:?}\n{code}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
    semantic.scoping().root_unresolved_references().keys().map(ToString::to_string).collect()
}

#[test]
fn no_compiled_output_uses_a_name_that_the_source_does_not_declare() {
    let mut found = Vec::new();
    for root in ROOTS {
        files(&repo().join(root), &mut found);
    }
    let options = Options { jsx_in_js: true, outlining: Outlining::On };
    let (mut compiled, mut failures) = (0, Vec::new());
    for path in &found {
        let name = path.strip_prefix(repo()).unwrap_or(path).to_string_lossy().into_owned();
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let Outcome::Compiled { code, .. } = compile(&Input { name: &name, source: &source, map: false, options }) else {
            continue;
        };
        compiled += 1;
        let added: Vec<String> = unresolved(&name, &code)
            .difference(&unresolved(&name, &source))
            .filter(|n| !COMPILER_GLOBALS.contains(&n.as_str()))
            .cloned()
            .collect();
        if !added.is_empty() {
            failures.push(format!("{name}: the output uses {added:?}, which nothing declares"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The guard read compiled output: a corpus that compiles nothing proves nothing.
    assert!(compiled >= 60, "only {compiled} of {} files were compiled", found.len());
}
