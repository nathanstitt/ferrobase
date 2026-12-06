//! React Compiler in Rust (`oxc_react_compiler`) against the Babel plugin (`babel-plugin-react-compiler`).
//!
//! The reference is Babel's output for each file of `tests/fixture-babel-expected/files.txt`, made by
//! `tools/regenerate-react-compiler-expected.mjs` (Node; a developer runs it, never a test). The two outputs are
//! printed again by one printer (Oxc 0.143, no comments), so that only the code counts. Each file is in exactly
//! one class, and `counts.json` records the count of each class:
//! - `unchanged`: the two compilers change nothing.
//! - `equal`: the two printed texts are equal.
//! - `normalised`: the two texts are equal after [`normalise`], and not before.
//! - `known-difference`: the texts differ after [`normalise`], the two lists of memo cache sizes have one length,
//!   and `differences.json` records the file with a reason, the two lists and the exact lines that differ.
//!
//! Any other file fails, and so does a record of `differences.json` that no file uses.
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use ferrobase_react_compiler::{COMPILER_CRATE, COMPILER_VERSION, Input, Outcome, compile, reprint};

const REGENERATE: &str = "node tools/regenerate-react-compiler-expected.mjs";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn expected() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-babel-expected")
}
fn json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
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

/// Two changes that do not change what the code does, applied to a text of [`reprint`]:
/// 1. A line that is only `;` (an empty statement) is removed. Babel's plugin puts one before some `try` blocks.
/// 2. Each name `_temp`, `_temp<digits>` (a callback that the compiler moved out to module level) becomes
///    `_temp#<k>`, with `k` the order of its first use. The two compilers number these names in another way.
fn normalise(code: &str) -> String {
    let lines = code.lines().filter(|line| line.trim() != ";");
    let text: String = lines.flat_map(|line| [line, "\n"]).collect();
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let mut flush = |word: &mut String, out: &mut String| {
        let digits = word.strip_prefix("_temp").filter(|d| d.chars().all(|c| c.is_ascii_digit()));
        if digits.is_some() {
            let next = names.len();
            let k = *names.entry(word.clone()).or_insert(next);
            out.push_str(&format!("_temp#{k}"));
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() || c == '_' || c == '$' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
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

#[test]
fn the_normalisation_changes_only_empty_statements_and_temp_names() {
    let rust =
        "function A() {\n\tuseX(_temp10, _temp);\n\tfor (;;) {}\n}\nfunction _temp() {}\nfunction _temp10() {}\nconst _temperature = 1;\n";
    let babel = "function A() {\n\t;\n\tuseX(_temp0, _temp);\n\tfor (;;) {}\n}\nfunction _temp() {}\nfunction _temp0() {}\nconst _temperature = 1;\n";
    assert_eq!(normalise(rust), normalise(babel));
    assert_eq!(
        normalise(rust),
        "function A() {\n\tuseX(_temp#0, _temp#1);\n\tfor (;;) {}\n}\nfunction _temp#1() {}\nfunction _temp#0() {}\nconst _temperature = 1;\n"
    );
    // Two names that are used in another order stay different.
    assert_ne!(normalise("f(_temp, _temp2);\n"), normalise("f(_temp2, _temp2);\n"));
    assert_eq!(line_diff("a\nb\nc\n", "a\nx\nc\n"), ["rust: b", "babel: x"]);
}

#[test]
fn the_expected_files_are_for_the_pinned_versions() {
    let versions = json(&expected().join("versions.json"));
    // The Babel side: the exact pins of the tool's own packages.
    let tool = json(&repo().join("tools/react-compiler-reference/package.json"));
    let pins = tool["devDependencies"].as_object().unwrap();
    assert!(!pins.is_empty());
    for (name, pin) in pins {
        assert_eq!(&versions[name], pin, "{name} changed in tools/react-compiler-reference/package.json: run `{REGENERATE}`");
    }
    // The Rust side: the crate's version.
    assert_eq!(
        versions[COMPILER_CRATE], COMPILER_VERSION,
        "{COMPILER_CRATE} changed: change the tool's header and OXC_REACT_COMPILER, then run `{REGENERATE}`"
    );
    // The tool's header states the pair.
    let header = std::fs::read_to_string(repo().join("tools/regenerate-react-compiler-expected.mjs")).unwrap();
    for name in ["babel-plugin-react-compiler", COMPILER_CRATE] {
        let line = format!("{name} {}", versions[name].as_str().unwrap());
        assert!(header.contains(&line), "the header of the tool does not state `{line}`");
    }
}

#[test]
fn each_file_is_in_one_class_and_the_counts_are_the_recorded_counts() {
    let files: Vec<String> =
        std::fs::read_to_string(expected().join("files.txt")).unwrap().lines().filter(|l| !l.is_empty()).map(String::from).collect();
    assert!(files.len() >= 30, "files.txt has {} files", files.len());
    assert!(files.iter().filter(|f| f.contains("/tests/corpus/")).count() >= 15, "the hand-written corpus is not in files.txt");
    let known = json(&expected().join("differences.json"));
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut failures = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let n = index + 1;
        let source = std::fs::read_to_string(repo().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        let ours = compile(&Input { name: file, source: &source, map: false });
        if expected().join(format!("{n}.expected.err")).is_file() {
            failures.push(format!("{file}: Babel cannot read it; take it out of the corpus"));
            continue;
        }
        if expected().join(format!("{n}.expected.unchanged")).is_file() {
            match ours {
                Outcome::Unchanged { .. } => *counts.entry("unchanged").or_default() += 1,
                other => failures.push(format!("{file}: Babel changes nothing, the crate gives {other:?}")),
            }
            continue;
        }
        let babel = std::fs::read_to_string(expected().join(format!("{n}.expected.txt"))).unwrap();
        let Outcome::Compiled { code, .. } = ours else {
            failures.push(format!("{file}: Babel compiles it, the crate gives {ours:?}"));
            continue;
        };
        if babel.contains("react/compiler-runtime") {
            assert!(!caches(&babel).is_empty(), "{file}: Babel's output imports the runtime and has no cache; the scan of `_c(` is wrong");
        }
        let ours = reprint(file, &code).unwrap_or_else(|e| panic!("{file}: reprint of the crate's output: {e}"));
        let babel = reprint(file, &babel).unwrap_or_else(|e| panic!("{file}: reprint of Babel's output: {e}"));
        let (our_caches, babel_caches) = (caches(&ours), caches(&babel));
        let record = &known[file.as_str()];
        let class = if ours == babel {
            "equal"
        } else if normalise(&ours) == normalise(&babel) {
            "normalised"
        } else if our_caches.len() == babel_caches.len()
            && record["rust"] == serde_json::json!(our_caches)
            && record["babel"] == serde_json::json!(babel_caches)
            && record["reason"].as_str().is_some_and(|reason| !reason.is_empty())
            && record["lines"] == serde_json::json!(line_diff(&normalise(&ours), &normalise(&babel)))
        {
            "known-difference"
        } else {
            let lines = serde_json::to_string_pretty(&line_diff(&normalise(&ours), &normalise(&babel))).unwrap();
            failures.push(format!("{file}: the crate has the caches {our_caches:?}, Babel has {babel_caches:?}; the lines:\n{lines}"));
            continue;
        };
        *counts.entry(class).or_default() += 1;
    }
    assert!(failures.is_empty(), "{} files differ from Babel:\n{}", failures.len(), failures.join("\n"));
    assert!(counts.get("equal").copied().unwrap_or(0) > 0, "no file was compiled to Babel's text");
    // A file that is in the list and is no longer different must leave the list.
    assert_eq!(
        counts.get("known-difference").copied().unwrap_or(0),
        known.as_object().unwrap().len() as u64,
        "differences.json has an entry that is not used"
    );
    let recorded = json(&expected().join("counts.json"));
    assert_eq!(serde_json::to_value(&counts).unwrap(), recorded, "the counts changed: review, then write counts.json again");
}
