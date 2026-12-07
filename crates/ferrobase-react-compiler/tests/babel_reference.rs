//! React Compiler in Rust (`oxc_react_compiler`) against the Babel plugin (`babel-plugin-react-compiler`).
//!
//! The reference is Babel's output and logger events for each file of `tests/fixture-babel-expected/files.txt`,
//! made by `tools/regenerate-react-compiler-expected.mjs` (Node; a developer runs it, never a test). The list is
//! the `.ts`, `.tsx`, `.js` and `.jsx` files of [`ROOTS`]; the test walks the roots again, so a new file that is not in the list
//! fails.
//!
//! The text. The two outputs are printed again by one printer (Oxc 0.158, no comments), so that only the code
//! counts. Each file is in exactly one text class:
//! - `unchanged`: the two compilers change nothing.
//! - `equal`: the two printed texts are equal.
//! - `normalised`: the two texts are equal after [`normalise`], and not before.
//! - `known-difference`: the texts differ after [`normalise`], the two lists of memo cache sizes have one length
//!   (or the functions differ too, so a function is compiled on one side only and `events` records that; or the
//!   plugin compiled a function with no memo slot, so a cache can be on one side only), and `differences.json`
//!   records the file's `text` with the two lists, the exact lines that differ, and a hash of the crate's
//!   normalised output. When the plugin changes nothing and the crate compiles a function that the plugin skipped
//!   (`events` records it), the plugin's text is the source; when the crate changes nothing and the plugin compiles
//!   a function that the crate skipped (`events` records it), the crate's text is the source.
//!
//! A pragma comment that changes the build (`@jsx…`, `@flow`) must be in both outputs or in neither.
//!
//! The functions. For each file, a summary of each side: the functions skipped (with the category and the
//! place of each diagnostic), the notes of the functions that were compiled, and the count of opted-out
//! functions (see [`babel_summary`] and [`rust_summary`]). Each file is in one events class: `equal`, or
//! `known-difference` when `differences.json` records the file's `events` as the two summaries.
//!
//! `counts.json` records the count of each class. Any other file fails, and so does a record that no file uses.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

use ferrobase_react_compiler::{COMPILER_CRATE, COMPILER_VERSION, Input, Options, Outcome, Outlining, Skipped, compile, reprint};
use oxc_allocator::{Allocator, Vec as ArenaVec};
use oxc_ast::ast::{BindingIdentifier, IdentifierReference, Statement};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use serde_json::{Value, json};

const REGENERATE: &str = "node tools/regenerate-react-compiler-expected.mjs";
const RESCAN: &str = "node tools/regenerate-react-compiler-expected.mjs --scan";
const TOOL: &str = "tools/regenerate-react-compiler-expected.mjs";

/// The directories of the corpus, as the tool has them (`ROOTS` in the tool).
const ROOTS: [&str; 7] = [
    "crates/ferrobase-react-compiler/tests/corpus",
    "example/app",
    "example/lib",
    "e2e-native/fixture/app",
    "e2e-native/fixture/lib",
    "crates/ferrobase-build/tests/fixture-routes/app",
    "crates/ferrobase-build/tests/fixture-routes/lib",
];

/// The Babel packages that make the records: each must be in `versions.json` and in the tool's lockfile.
const BABEL_PACKAGES: [&str; 8] = [
    "@babel/core",
    "@babel/generator",
    "@babel/parser",
    "@babel/plugin-syntax-jsx",
    "@babel/plugin-syntax-typescript",
    "@babel/traverse",
    "@babel/types",
    "babel-plugin-react-compiler",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn expected() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-babel-expected")
}
fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}; run `{REGENERATE}`", path.display()))
}
fn json(path: &Path) -> Value {
    serde_json::from_str(&read(path)).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The files under `dir`, with no `node_modules` directory and no symbolic link.
fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let entry = entry.unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        // The type of the entry itself: a symbolic link is neither a directory nor a file, as in the tool.
        let kind = entry.file_type().unwrap_or_else(|e| panic!("{}: {e}", entry.path().display()));
        let path = entry.path();
        if kind.is_dir() {
            if path.file_name().is_some_and(|name| name != "node_modules") {
                walk(&path, found);
            }
        } else if kind.is_file() {
            found.push(path);
        }
    }
}

/// The files of [`ROOTS`] that the tool takes: `.ts`, `.tsx`, `.js` and `.jsx`, not `.d.ts`, no `node_modules`;
/// sorted.
fn scan() -> Vec<String> {
    let mut files = Vec::new();
    for root in ROOTS {
        let mut found = Vec::new();
        walk(&repo().join(root), &mut found);
        for path in found {
            let name = path.to_string_lossy().replace('\\', "/");
            let script = [".ts", ".tsx", ".js", ".jsx"].iter().any(|extension| name.ends_with(extension));
            if script && !name.ends_with(".d.ts") {
                let relative = path.strip_prefix(repo()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                files.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    // The tool sorts by UTF-16 code units; the names are ASCII, so the byte order is the same.
    files.sort();
    files
}

fn files() -> Vec<String> {
    read(&expected().join("files.txt")).lines().filter(|l| !l.is_empty()).map(String::from).collect()
}

/// The sizes of the memo caches of compiled code, in order: each `_c(<n>)` or `_c2(<n>)`.
fn caches(code: &str) -> Vec<u32> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("_c") {
        let rest = code[at + 2..].trim_start_matches(|c: char| c.is_ascii_digit());
        let before = code[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') {
            continue;
        }
        if let Some(number) = rest.strip_prefix('(').and_then(|r| r.split(')').next()).and_then(|n| n.parse().ok()) {
            found.push(number);
        }
    }
    found
}

/// The syntax of a file, as the crate reads it: by its extension, and JavaScript with JSX.
fn source_type(name: &str) -> SourceType {
    let source_type = SourceType::from_path(name).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    if source_type.is_javascript() { source_type.with_jsx(true) } else { source_type }
}

/// The empty statements and the `_temp` names of a program.
#[derive(Default)]
struct Normalisable {
    empty: Vec<Span>,
    temps: Vec<(Span, String)>,
}

fn is_temp(name: &str) -> bool {
    name.strip_prefix("_temp").is_some_and(|digits| digits.chars().all(|c| c.is_ascii_digit()))
}

impl<'a> Visit<'a> for Normalisable {
    // Only an item of a list of statements: an empty statement that is the body of `while`, `for` or `if` is
    // code, and the text does not parse without it.
    fn visit_statements(&mut self, it: &ArenaVec<'a, Statement<'a>>) {
        self.empty.extend(it.iter().filter_map(|statement| match statement {
            Statement::EmptyStatement(empty) => Some(empty.span),
            _ => None,
        }));
        walk::walk_statements(self, it);
    }
    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        if is_temp(&it.name) {
            self.temps.push((it.span, it.name.to_string()));
        }
    }
    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        if is_temp(&it.name) {
            self.temps.push((it.span, it.name.to_string()));
        }
    }
}

/// Two changes that do not change what the code does, made on the syntax tree of a text of [`reprint`], and
/// printed again by [`reprint`]. Text in a string, a template or a comment does not change.
/// 1. An empty statement that is an item of a list of statements (a block, a function body, a `case`, the
///    program) is removed. Babel's plugin puts one before some `try` blocks.
/// 2. Each name `_temp`, `_temp<digits>` (a callback that the compiler moved out to module level) becomes
///    `_temp_<k>`, with `k` the order of its first place in the text. The two compilers number these names in
///    another way.
fn normalise(name: &str, code: &str) -> String {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type(name)).parse();
    assert!(!parsed.fatal_error && parsed.diagnostics.is_empty(), "{name}: the normalisation cannot parse the text");
    let mut found = Normalisable::default();
    found.visit_program(&parsed.program);
    found.temps.sort_by_key(|(span, _)| span.start);
    let mut order: HashMap<String, usize> = HashMap::new();
    let mut edits: Vec<(Span, String)> = found.empty.iter().map(|span| (*span, String::new())).collect();
    for (span, temp) in found.temps {
        let next = order.len();
        let k = *order.entry(temp).or_insert(next);
        edits.push((span, format!("_temp_{k}")));
    }
    edits.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
    edits.dedup_by_key(|(span, _)| span.start);
    let mut text = code.to_string();
    for (span, replacement) in edits {
        text.replace_range(span.start as usize..span.end as usize, &replacement);
    }
    reprint(name, &text).unwrap_or_else(|e| panic!("{name}: the normalised text does not parse: {e}"))
}

/// The comments of `code` that change the build: the JSX pragmas and `@flow`, in order.
fn pragmas(name: &str, code: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, source_type(name)).parse();
    let marks = ["@jsx", "@flow"];
    parsed
        .program
        .comments
        .iter()
        .map(|comment| comment.span().source_text(code).split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| marks.iter().any(|mark| text.contains(mark)))
        .collect()
}

/// FNV-1a, 64 bits, as hex: a hash with no dependency, to pin a text.
fn hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The lines that differ, in order: `rust: <line>` for a line of `rust` only, `babel: <line>` for a line of
/// `babel` only (a longest common subsequence of lines).
fn line_diff(rust: &str, babel: &str) -> Vec<String> {
    let (a, b): (Vec<&str>, Vec<&str>) = (rust.lines().collect(), babel.lines().collect());
    let mut common = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i][j] = if a[i] == b[j] { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut diff) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            (i, j) = (i + 1, j + 1);
        } else if j == b.len() || (i < a.len() && common[i + 1][j] >= common[i][j + 1]) {
            diff.push(format!("rust: {}", a[i].trim()));
            i += 1;
        } else {
            diff.push(format!("babel: {}", b[j].trim()));
            j += 1;
        }
    }
    diff
}

/// A diagnostic in a summary: `(category, line, column)`.
type Diagnostic = (String, u64, u64);
/// A skipped function in a summary: its place, and its diagnostics.
type SkippedSummary = BTreeMap<(u64, u64), BTreeSet<Diagnostic>>;

fn diagnostics_json(diagnostics: &BTreeSet<Diagnostic>) -> Vec<Value> {
    diagnostics.iter().map(|(category, line, column)| json!([category, line, column])).collect()
}

/// One side's functions, as JSON: `opted_out` (a count), `skipped` (each function with its diagnostics), `notes`
/// (each diagnostic of a function that was compiled, or of no function). A diagnostic is `[category, line,
/// column]`. All lists are sorted, with no repeats: Babel gives one event for each place of a diagnostic, the
/// crate one diagnostic with each place.
fn summary(opted_out: u64, skipped: &SkippedSummary, notes: &BTreeSet<Diagnostic>) -> Value {
    let skipped: Vec<Value> = skipped
        .iter()
        .map(|((line, column), diagnostics)| json!({ "function": [line, column], "diagnostics": diagnostics_json(diagnostics) }))
        .collect();
    json!({ "opted_out": opted_out, "skipped": skipped, "notes": diagnostics_json(notes) })
}

fn place(value: &Value) -> Option<(u64, u64)> {
    Some((value.get(0)?.as_u64()?, value.get(1)?.as_u64()?))
}

/// The summary of Babel's events for one file (`events.json`). A function is compiled when it has a `compiled`
/// event; a function with an `error`, `diagnostic` or `pipeline-error` event and no `compiled` event is skipped;
/// each other diagnostic is a note.
fn babel_summary(file: &str, events: &[Value]) -> Value {
    let compiled: BTreeSet<(u64, u64)> = events.iter().filter(|e| e["kind"] == "compiled").filter_map(|e| place(&e["function"])).collect();
    let (mut opted_out, mut skipped, mut notes) = (0, SkippedSummary::new(), BTreeSet::new());
    for event in events {
        let category = event["category"].as_str().unwrap_or("pipeline-error").to_string();
        let places: Vec<(u64, u64)> = event["places"].as_array().map(|list| list.iter().filter_map(place).collect()).unwrap_or_default();
        match event["kind"].as_str() {
            Some("compiled") => {}
            Some("opted-out") => opted_out += 1,
            Some("error" | "diagnostic" | "pipeline-error") => {
                // A diagnostic with no place is at (0, 0), as in the crate.
                let places = if places.is_empty() { vec![(0, 0)] } else { places };
                let found = places.into_iter().map(|(line, column)| (category.clone(), line, column));
                match place(&event["function"]) {
                    Some(function) if !compiled.contains(&function) => skipped.entry(function).or_default().extend(found),
                    _ => notes.extend(found),
                }
            }
            _ => panic!("{file}: an event of a kind that the test does not know: {event}"),
        }
    }
    summary(opted_out, &skipped, &notes)
}

/// The category of a diagnostic of the crate: `[ReactCompiler] <category>: <reason>`.
fn category(reason: &str) -> String {
    let text = reason.strip_prefix("[ReactCompiler] ").unwrap_or(reason);
    text.split_once(": ").map_or(text, |(category, _)| category).to_string()
}

/// The summary of the crate's result, in the form of [`babel_summary`]. An entry with no name (diagnostics
/// outside each function) gives notes.
fn rust_summary(skipped: &[Skipped], notes: &[Skipped], opted_out: usize) -> Value {
    let (mut functions, mut all_notes) = (SkippedSummary::new(), BTreeSet::new());
    for entry in skipped {
        if entry.name.is_none() {
            continue;
        }
        let function = functions.entry((entry.line.into(), entry.column.into())).or_default();
        for diagnostic in &entry.diagnostics {
            function.insert((category(&diagnostic.reason), diagnostic.line.into(), diagnostic.column.into()));
        }
    }
    for entry in notes.iter().chain(skipped.iter().filter(|entry| entry.name.is_none())) {
        for diagnostic in &entry.diagnostics {
            all_notes.insert((category(&diagnostic.reason), diagnostic.line.into(), diagnostic.column.into()));
        }
    }
    summary(opted_out as u64, &functions, &all_notes)
}

#[test]
fn the_normalisation_changes_only_empty_statements_and_temp_names() {
    let name = "app/a.tsx";
    let rust =
        "function A() {\n\tuseX(_temp10, _temp);\n\tfor (;;) {}\n}\nfunction _temp() {}\nfunction _temp10() {}\nconst _temperature = 1;\n";
    let babel = "function A() {\n\t;\n\tuseX(_temp0, _temp);\n\tfor (;;) {}\n}\nfunction _temp() {}\nfunction _temp0() {}\nconst _temperature = 1;\n";
    assert_eq!(normalise(name, rust), normalise(name, babel));
    assert_eq!(
        normalise(name, rust),
        "function A() {\n\tuseX(_temp_0, _temp_1);\n\tfor (;;) {}\n}\nfunction _temp_1() {}\nfunction _temp_0() {}\nconst _temperature = 1;\n"
    );
    // Two names that are used in another order stay different.
    assert_ne!(normalise(name, "f(_temp, _temp2);\n"), normalise(name, "f(_temp2, _temp2);\n"));
    // Text in a string or a template does not change: a line that is only `;`, a `_temp` name.
    let template = "const a = `x\n;\ny`;\n";
    assert_eq!(normalise(name, template), template);
    let string = "const b = \"_temp1\";\nconst c = `${_temp1}_temp1`;\n";
    assert_eq!(normalise(name, string), "const b = \"_temp1\";\nconst c = `${_temp_0}_temp1`;\n");
    assert_eq!(line_diff("a\nb\nc\n", "a\nx\nc\n"), ["rust: b", "babel: x"]);
}

#[test]
fn an_empty_statement_that_is_the_body_of_a_statement_stays() {
    let name = "app/a.tsx";
    assert_ne!(normalise(name, "while (x);\nf();\n"), normalise(name, "while (x) f();\n"));
    assert_eq!(normalise(name, "if (a) ; else b();\n"), reprint(name, "if (a) ; else b();\n").unwrap_or_default());
    assert_eq!(normalise(name, "for (;;) ;\n"), reprint(name, "for (;;) ;\n").unwrap_or_default());
    // In a list of statements (a block, a function body, a case, the program) it goes.
    let listed = "function f() {\n\t;\n\tswitch (a) {\n\t\tcase 1:\n\t\t;\n\t\tg();\n\t}\n\t{ ; }\n}\n;\n";
    let bare = "function f() {\n\tswitch (a) {\n\t\tcase 1:\n\t\tg();\n\t}\n\t{}\n}\n";
    assert_eq!(normalise(name, listed), normalise(name, bare));
}

#[test]
fn a_skipped_function_pairs_each_category_with_its_place() {
    let event = |category: &str, line: u64| json!({ "kind": "error", "function": [1, 1], "category": category, "places": [[line, 1]] });
    let babel = babel_summary("a.tsx", &[event("Refs", 2), event("Refs", 3), event("Hooks", 4)]);
    let diagnostic = |category: &str, line: u32| ferrobase_react_compiler::CompilerDiagnostic {
        line,
        column: 1,
        reason: format!("[ReactCompiler] {category}: a reason"),
    };
    let skipped = |diagnostics| vec![Skipped { line: 1, column: 1, name: Some("A".to_string()), diagnostics }];
    let rust_other = rust_summary(&skipped(vec![diagnostic("Refs", 2), diagnostic("Hooks", 3), diagnostic("Hooks", 4)]), &[], 0);
    assert_ne!(babel, rust_other);
    let rust_same = rust_summary(&skipped(vec![diagnostic("Refs", 2), diagnostic("Refs", 3), diagnostic("Hooks", 4)]), &[], 0);
    assert_eq!(babel, rust_same);
}

/// Makes a symbolic link at `link` to `target`.
fn symlink(target: &Path, link: &Path) {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let made =
        if target.is_dir() { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) };
    made.unwrap_or_else(|e| panic!("{}: {e}", link.display()));
}

#[test]
fn the_scan_skips_symbolic_links_as_the_tool_does() {
    let root = std::env::temp_dir().join(format!("ferrobase-rc-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (inside, outside) = (root.join("root"), root.join("outside"));
    for dir in [&inside, &outside] {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(inside.join("a.tsx"), "").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(outside.join("b.tsx"), "").unwrap_or_else(|e| panic!("{e}"));
    symlink(&outside.join("b.tsx"), &inside.join("link.tsx"));
    symlink(&outside, &inside.join("linked-dir"));
    let mut found = Vec::new();
    walk(&inside, &mut found);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(found, [inside.join("a.tsx")]);
    // The tool's walk takes only entries that are a directory or a file, never a link.
    let tool = read(&repo().join(TOOL));
    assert!(tool.contains("entry.isSymbolicLink()"), "the tool's walk must skip symbolic links");
}

#[test]
fn pragmas_are_the_comments_that_change_the_build() {
    let code = "/** @jsxImportSource custom */\n// a comment\n/* @flow */\nexport const a = 1;\n";
    assert_eq!(pragmas("app/a.tsx", code), ["/** @jsxImportSource custom */", "/* @flow */"]);
}

#[test]
fn the_list_of_files_is_the_list_of_the_roots() {
    let tool = read(&repo().join(TOOL));
    for root in ROOTS {
        assert!(tool.contains(&format!("'{root}'")), "the tool does not walk {root}: change ROOTS in the tool and in this test");
    }
    let (scanned, listed) = (scan(), files());
    let missing: Vec<_> = scanned.iter().filter(|file| !listed.contains(file)).collect();
    let extra: Vec<_> = listed.iter().filter(|file| !scanned.contains(file)).collect();
    assert!(missing.is_empty() && extra.is_empty(), "files.txt is old: not listed {missing:?}, not found {extra:?}; run `{RESCAN}`");
    assert_eq!(scanned, listed, "files.txt is not sorted: run `{RESCAN}`");
}

#[test]
fn the_expected_files_are_for_the_pinned_versions() {
    let versions = json(&expected().join("versions.json"));
    let babel = versions["babel"].as_object().unwrap_or_else(|| panic!("versions.json has no `babel`: run `{REGENERATE}`"));
    let names: Vec<&str> = babel.keys().map(String::as_str).collect();
    assert_eq!(names, BABEL_PACKAGES, "versions.json names other Babel packages: run `{REGENERATE}`");
    // The Babel side: the exact pins of the tool's own packages, and the lockfile for each package.
    let tool = json(&repo().join("tools/react-compiler-reference/package.json"));
    let pins = tool["devDependencies"].as_object().unwrap_or_else(|| panic!("the tool's package.json has no devDependencies"));
    for (name, pin) in pins {
        assert_eq!(&babel[name], pin, "{name} changed in tools/react-compiler-reference/package.json: run `{REGENERATE}`");
    }
    let lock = read(&repo().join("tools/react-compiler-reference/pnpm-lock.yaml"));
    for (name, version) in babel {
        let version = version.as_str().unwrap_or_default();
        let entry = if name.starts_with('@') { format!("\n  '{name}@{version}':") } else { format!("\n  {name}@{version}:") };
        assert!(
            lock.contains(&entry),
            "{name} {version} is not in the tool's lockfile: run `pnpm install` in tools/react-compiler-reference/, then `{REGENERATE}`"
        );
    }
    // The Rust side: the crate's version.
    assert_eq!(
        versions["rust"][COMPILER_CRATE], COMPILER_VERSION,
        "{COMPILER_CRATE} changed: change the tool's header and OXC_REACT_COMPILER, then run `{REGENERATE}`"
    );
    // The tool's header states the pair, and the revisions are recorded.
    let header = read(&repo().join(TOOL));
    for line in [
        format!("babel-plugin-react-compiler {}", babel["babel-plugin-react-compiler"].as_str().unwrap_or_default()),
        format!("{COMPILER_CRATE} {COMPILER_VERSION}"),
    ] {
        assert!(header.contains(&line), "the header of the tool does not state `{line}`");
    }
    for key in ["port", "plugin", "gap"] {
        assert!(versions["revisions"][key].as_str().is_some_and(|text| !text.is_empty()), "versions.json has no revision `{key}`");
    }
    // The revisions were found for one version of the crate: after an upgrade, they must be found again.
    assert_eq!(
        versions["revisions"]["for"], COMPILER_VERSION,
        "the revisions of versions.json are not for {COMPILER_CRATE} {COMPILER_VERSION}: do the upgrade steps in the header of {TOOL}"
    );
}

#[test]
fn each_file_is_in_one_class_and_the_counts_are_the_recorded_counts() {
    let files = files();
    assert!(files.len() >= 30, "files.txt has {} files", files.len());
    assert!(files.iter().filter(|f| f.contains("/tests/corpus/")).count() >= 30, "the hand-written corpus is not in files.txt");
    // Each line has exactly one record, and there is no record for a line that is not there.
    let records: BTreeSet<String> = std::fs::read_dir(expected())
        .unwrap_or_else(|e| panic!("{e}"))
        .map(|entry| entry.unwrap_or_else(|e| panic!("{e}")).file_name().to_string_lossy().to_string())
        .filter(|name| name.contains(".expected."))
        .collect();
    let wanted: BTreeSet<String> =
        (1..=files.len()).flat_map(|n| ["txt", "unchanged", "err"].map(|kind| format!("{n}.expected.{kind}"))).collect();
    let stray: Vec<_> = records.difference(&wanted).collect();
    assert!(stray.is_empty(), "records for no line of files.txt: {stray:?}; run `{REGENERATE}`");

    let known = json(&expected().join("differences.json"));
    let known = known.as_object().unwrap_or_else(|| panic!("differences.json is not an object"));
    let events = json(&expected().join("events.json"));
    let mut text_counts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut event_counts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut used: BTreeSet<(String, &str)> = BTreeSet::new();
    let mut failures = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let n = index + 1;
        let present: Vec<&str> =
            ["txt", "unchanged", "err"].into_iter().filter(|kind| records.contains(&format!("{n}.expected.{kind}"))).collect();
        if present.len() != 1 {
            failures.push(format!("{file}: line {n} has the records {present:?}, not one; run `{REGENERATE}`"));
            continue;
        }
        if present == ["err"] {
            failures.push(format!("{file}: Babel cannot read it; take it out of the corpus"));
            continue;
        }
        let record = known.get(file.as_str()).cloned().unwrap_or(Value::Null);
        let reason_ok = record["reason"].as_str().is_some_and(|reason| !reason.is_empty());
        let source = read(&repo().join(file));
        // A `.js` file with JSX, as Babel's JSX syntax plugin reads it. Function outlining on, as the Babel plugin's
        // default (the web build's setting).
        let options = Options { jsx_in_js: true, outlining: Outlining::On };
        let ours = compile(&Input { name: file, source: &source, map: false, options });

        // The functions.
        let babel_events = events[file.as_str()]
            .as_array()
            .unwrap_or_else(|| panic!("{file}: events.json has no events for the file; run `{REGENERATE}`"));
        let babel_side = babel_summary(file, babel_events);
        let rust_side = match &ours {
            Outcome::Compiled { skipped, notes, opted_out, .. } | Outcome::Unchanged { skipped, notes, opted_out } => {
                rust_summary(skipped, notes, *opted_out)
            }
            Outcome::Failed { reason } => {
                failures.push(format!("{file}: the crate fails: {reason}"));
                continue;
            }
            Outcome::AlreadyCompiled => {
                failures.push(format!("{file}: the crate takes it as compiled before; take it out of the corpus"));
                continue;
            }
        };
        let events_differ = rust_side != babel_side;
        if rust_side == babel_side {
            *event_counts.entry("equal").or_default() += 1;
        } else if reason_ok && record["events"] == json!({ "rust": rust_side, "babel": babel_side }) {
            *event_counts.entry("known-difference").or_default() += 1;
            used.insert((file.clone(), "events"));
        } else {
            let both = serde_json::to_string(&json!({ "rust": rust_side, "babel": babel_side })).unwrap_or_default();
            failures.push(format!("{file}: the functions differ: {both}"));
        }

        // The text.
        let babel = if present == ["unchanged"] {
            match &ours {
                Outcome::Unchanged { .. } => {
                    *text_counts.entry("unchanged").or_default() += 1;
                    continue;
                }
                // The plugin skipped a function that the crate compiled: the plugin's output is the input.
                Outcome::Compiled { .. } if events_differ => source.clone(),
                other => {
                    failures.push(format!("{file}: Babel changes nothing, the crate gives {other:?}"));
                    continue;
                }
            }
        } else {
            read(&expected().join(format!("{n}.expected.txt")))
        };
        // A function that the plugin compiled with no memo slot: a cache on the crate's side only is not a function
        // that one side did not compile.
        let babel_compiled_with_no_slot = babel_events.iter().any(|e| e["kind"] == "compiled" && e["memoSlots"].as_u64() == Some(0));
        let code = match ours {
            Outcome::Compiled { code, .. } => code,
            // The crate skipped a function that the plugin compiled: the crate's output is the input.
            Outcome::Unchanged { .. } if events_differ => source.clone(),
            other => {
                failures.push(format!("{file}: Babel compiles it, the crate gives {other:?}"));
                continue;
            }
        };
        if babel.contains("react/compiler-runtime") {
            assert!(!caches(&babel).is_empty(), "{file}: Babel's output imports the runtime and has no cache; the scan of `_c(` is wrong");
        }
        let babel_slots: BTreeSet<u64> = babel_events.iter().filter_map(|e| e["memoSlots"].as_u64()).filter(|slots| *slots > 0).collect();
        let babel_caches: BTreeSet<u64> = caches(&babel).into_iter().map(u64::from).collect();
        assert_eq!(babel_slots, babel_caches, "{file}: Babel's events and Babel's output have other caches; run `{REGENERATE}`");
        let (our_pragmas, babel_pragmas) = (pragmas(file, &code), pragmas(file, &babel));
        if our_pragmas != babel_pragmas {
            failures.push(format!("{file}: the pragma comments differ: the crate has {our_pragmas:?}, Babel has {babel_pragmas:?}"));
            continue;
        }
        let ours = reprint(file, &code).unwrap_or_else(|e| panic!("{file}: reprint of the crate's output: {e}"));
        let babel = reprint(file, &babel).unwrap_or_else(|e| panic!("{file}: reprint of Babel's output: {e}"));
        let (our_caches, babel_caches) = (caches(&ours), caches(&babel));
        let (our_normal, babel_normal) = (normalise(file, &ours), normalise(file, &babel));
        let text = json!({
            "rust": our_caches,
            "babel": babel_caches,
            "lines": line_diff(&our_normal, &babel_normal),
            "rust_hash": hash(&our_normal),
        });
        let class = if ours == babel {
            "equal"
        } else if our_normal == babel_normal {
            "normalised"
        } else if (our_caches.len() == babel_caches.len() || events_differ || babel_compiled_with_no_slot)
            && reason_ok
            && record["text"] == text
        {
            // Another count of caches is a known difference only when a function is compiled on one side
            // only, which the file's `events` record also states.
            used.insert((file.clone(), "text"));
            "known-difference"
        } else {
            let text = serde_json::to_string_pretty(&text).unwrap_or_default();
            failures.push(format!("{file}: the text differs:\n{text}"));
            continue;
        };
        *text_counts.entry(class).or_default() += 1;
    }
    assert!(failures.is_empty(), "{} files differ from Babel:\n{}", failures.len(), failures.join("\n"));
    assert!(text_counts.get("equal").copied().unwrap_or(0) > 0, "no file was compiled to Babel's text");
    // A record that no file uses must leave the list.
    for (file, record) in known {
        for part in ["text", "events"] {
            if record.get(part).is_some() {
                assert!(used.contains(&(file.clone(), part)), "differences.json: the `{part}` of {file} is not used");
            }
        }
    }
    let counts = json!({ "text": text_counts, "events": event_counts });
    let recorded = json(&expected().join("counts.json"));
    assert_eq!(counts, recorded, "the counts changed: review, then write counts.json again");
}
