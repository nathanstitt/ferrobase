//! The view-config codegen of the native build (`swc_react_native_codegen`) against React Native's own
//! (`@react-native/babel-plugin-codegen`).
//!
//! The reference is Babel's output for each component spec in `example/node_modules`, checked in under
//! `tests/fixture-codegen-expected/` and made by `tools/regenerate-codegen-expected.mjs` (Node; a developer
//! runs it, never a test). Babel's output is parsed and printed with the printer of the codegen,
//! so that only the code counts, not its layout or comments.
//!
//! The test needs the example's `node_modules` (`pnpm install --frozen-lockfile` in `example/`).
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, codegen_for_tests, reprint_for_tests, strip_flow_for_tests};

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn expected_dir() -> PathBuf {
    manifest_dir().join("tests/fixture-codegen-expected")
}

fn example_modules() -> PathBuf {
    let dir = manifest_dir().join("../../example/node_modules");
    assert!(dir.join("react-native").is_dir(), "{} is missing: run `pnpm install --frozen-lockfile` in example/", dir.display());
    dir
}

/// The lines of a file of the expected directory.
fn lines(file: &str) -> Vec<String> {
    let text = std::fs::read_to_string(expected_dir().join(file)).unwrap();
    text.lines().filter(|line| !line.is_empty()).map(String::from).collect()
}

/// The text that the crate writes for a color prop, for React Native versions that have no
/// `colorAttribute` export. React Native 0.88 has it (`ReactNativeStyleAttributes.js`), and its own
/// generator writes `….colorAttribute` alone.
const COLOR_FALLBACK: &str =
    "process: ((req)=>'default' in req ? req.default : req)(require('react-native/Libraries/StyleSheet/processColor'))";

/// The two known differences of spike Q1, made equal: the crate's `.colorAttribute ?? { process: … }`
/// becomes `.colorAttribute`, and `readonly ` at the start of a line (the crate writes it on the members
/// of a Flow `NativeCommands` interface: types only, which the Flow strip removes) goes away. Nothing
/// else changes.
fn normalise(text: &str) -> String {
    const START: &str = ".colorAttribute ?? {";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(START) {
        out.push_str(&rest[..at]);
        out.push_str(".colorAttribute");
        let after = rest[at + START.len()..].trim_start();
        let after = after.strip_prefix(COLOR_FALLBACK).unwrap_or_else(|| panic!("unknown colorAttribute form: {}", &rest[at..]));
        rest = after.trim_start().strip_prefix('}').unwrap_or_else(|| panic!("unknown colorAttribute form: {}", &rest[at..]));
    }
    out.push_str(rest);
    out.lines()
        .map(|line| {
            let body = line.trim_start();
            let indent = &line[..line.len() - body.len()];
            body.strip_prefix("readonly ").map_or_else(|| line.to_string(), |member| format!("{indent}{member}"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// For each spec, the crate's output equals Babel's: byte for byte through the same printer, or after the
/// two known normalisations. Where Babel's plugin changes nothing, the crate changes nothing; where it
/// fails, the crate fails. Any other difference fails and names the spec.
#[test]
fn codegen_equals_babel_for_each_spec() {
    // After an upgrade, say "run the tool again", not "differs".
    check_versions();
    let modules = example_modules();
    let specs = lines("specs.txt");
    assert!(specs.len() >= 16, "specs.txt has {} specs; React Native 0.88 alone has 16", specs.len());
    let (mut byte_equal, mut normalised_equal, mut unchanged, mut both_reject) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut differ = Vec::new();
    for (index, spec) in specs.iter().enumerate() {
        let file = modules.join(spec);
        assert!(
            file.is_file(),
            "{spec} does not exist: run `pnpm install --frozen-lockfile` in example/, or `node tools/regenerate-codegen-expected.mjs --scan`"
        );
        let id = format!("node_modules/{spec}");
        let source = std::fs::read_to_string(&file).unwrap();
        // React Native's generator rejects the spec (a package's compiled `lib/`, with no props type):
        // the build must fail on it too, not take the run-time path in silence.
        let rejected = expected_dir().join(format!("{}.expected.err", index + 1));
        if rejected.is_file() {
            let babel = std::fs::read_to_string(&rejected).unwrap();
            match codegen_for_tests(&id, &source) {
                Err(BuildError::NativeTransform { step: "codegen", file, .. }) if file == id => both_reject += 1,
                other => panic!("{spec}: Babel rejects it ({}), the crate gives {other:?}", babel.trim()),
            }
            continue;
        }
        // The codegen prints with the printer of the reprint already. Its output is not parsed again: SWC
        // prints some Flow types in a form that its Flow parser does not read (`{...}`).
        let ours = codegen_for_tests(&id, &source).unwrap_or_else(|e| panic!("{spec}: {e}"));
        // Babel's plugin changes nothing (the file passes the file test but has no view config): the
        // crate must change nothing either, exactly.
        if expected_dir().join(format!("{}.expected.unchanged", index + 1)).is_file() {
            let source = reprint_for_tests(&id, &source).unwrap_or_else(|e| panic!("{spec}: reprint of the source: {e}"));
            if ours == source {
                unchanged += 1;
            } else {
                differ.push(format!("{spec} (Babel changes nothing, the crate does)"));
            }
            continue;
        }
        let expected = std::fs::read_to_string(expected_dir().join(format!("{}.expected.js", index + 1))).unwrap();
        let babel = reprint_for_tests(&id, &expected).unwrap_or_else(|e| panic!("{spec}: reprint of Babel's output: {e}"));
        if ours == babel {
            byte_equal += 1;
        } else if normalise(&ours) == normalise(&babel) {
            normalised_equal += 1;
        } else {
            differ.push(spec.clone());
        }
    }
    eprintln!(
        "specs={} byte-equal={byte_equal} equal-after-normalising={normalised_equal} unchanged={unchanged} both-reject={both_reject} differ={}",
        specs.len(),
        differ.len()
    );
    assert!(differ.is_empty(), "the crate's output differs from Babel's for: {differ:#?}");
    let transformed = byte_equal + normalised_equal;
    assert_eq!(transformed + unchanged + both_reject, u64::try_from(specs.len()).unwrap());
    // The groups as the tool counted them: a spec cannot move from one group to another in silence.
    let counts: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(expected_dir().join("counts.json")).unwrap()).unwrap();
    assert_eq!(counts["transformed"].as_u64(), Some(transformed), "transformed specs; counts.json: {counts}");
    assert_eq!(counts["unchanged"].as_u64(), Some(unchanged), "unchanged specs; counts.json: {counts}");
    assert_eq!(counts["rejected"].as_u64(), Some(both_reject), "rejected specs; counts.json: {counts}");
    // The comparison ran on real output: most specs have a view config.
    assert!(transformed >= 16, "only {transformed} specs have a view config");
}

/// The package directory of a spec, as a path in `example/node_modules`: up to the package name after
/// the last `node_modules/` (`react-native`, `@scope/name`, `a/node_modules/b`). As the tool's `packageOf`.
fn package_of(spec: &str) -> String {
    let base = spec.rfind("node_modules/").map_or(0, |at| at + "node_modules/".len());
    let parts: Vec<&str> = spec[base..].split('/').collect();
    let take = if parts[0].starts_with('@') { 2 } else { 1 };
    format!("{}{}", &spec[..base], parts[..take].join("/"))
}

/// The expected files were made with the packages that the example has now: the Babel and codegen
/// packages (`tools`) and each package that `specs.txt` names (`specs`). After an upgrade, the tool must
/// run again; this check says so before the comparison reports a difference.
fn check_versions() {
    let modules = example_modules();
    let text = std::fs::read_to_string(expected_dir().join("versions.json")).unwrap();
    let versions: serde_json::Value = serde_json::from_str(&text).unwrap();
    let rerun = "run `node tools/regenerate-codegen-expected.mjs --scan`";
    let section =
        |name: &str| versions[name].as_object().cloned().unwrap_or_else(|| panic!("versions.json has no {name:?} object; {rerun}"));
    let (tools, specs) = (section("tools"), section("specs"));
    assert!(tools.contains_key("@react-native/babel-plugin-codegen"), "{text}");
    let mut named: Vec<String> = lines("specs.txt").iter().map(|spec| package_of(spec)).collect();
    named.sort();
    named.dedup();
    let recorded: Vec<String> = specs.keys().cloned().collect();
    assert_eq!(recorded, named, "versions.json does not record the packages of specs.txt; {rerun}");
    for (package, version) in tools.iter().chain(&specs) {
        let manifest = std::fs::read_to_string(modules.join(package).join("package.json"))
            .unwrap_or_else(|e| panic!("{package} is not installed ({e}): run `pnpm install --frozen-lockfile` in example/"));
        let installed: serde_json::Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(
            installed["version"].as_str(),
            version.as_str(),
            "{package}: the expected files were made with version {version}, and {} is installed; {rerun}",
            installed["version"]
        );
    }
}

#[test]
fn versions_of_the_expected_files_are_the_installed_versions() {
    check_versions();
}

#[test]
fn package_of_a_spec() {
    assert_eq!(package_of("react-native/Libraries/Components/Switch/SwitchNativeComponent.js"), "react-native");
    assert_eq!(package_of("@scope/name/src/specs/X.ts"), "@scope/name");
    assert_eq!(package_of("a/node_modules/b/src/XNativeComponent.js"), "a/node_modules/b");
    assert_eq!(package_of("a/node_modules/@s/b/specs/X.ts"), "a/node_modules/@s/b");
}

/// Why a Flow spec gets the codegen and the Flow strip in one pass: SWC prints React Native's
/// `<Props extends {...}>` as a member `__flow_spread;` with no type, and its Flow parser does not read
/// that again. A separate strip of the codegen's output fails.
#[test]
fn the_codegen_output_of_a_real_flow_spec_does_not_parse_again() {
    let spec = "react-native/Libraries/Utilities/codegenNativeComponent.js";
    let id = format!("node_modules/{spec}");
    let source = std::fs::read_to_string(example_modules().join(spec)).unwrap();
    let printed = codegen_for_tests(&id, &source).unwrap();
    assert!(printed.contains("__flow_spread;"), "{printed}");
    let error = strip_flow_for_tests(&id, &printed).unwrap_err();
    assert!(matches!(&error, BuildError::NativeTransform { step: "flow-strip", .. }), "{error}");
}

#[test]
fn normalise_changes_only_the_two_known_differences() {
    let crate_form = format!("a.colorAttribute ?? {{\n    {COLOR_FALLBACK}\n}};\ninterface C {{\n    readonly f: () => void;\n}}");
    assert_eq!(normalise(&crate_form), "a.colorAttribute;\ninterface C {\n    f: () => void;\n}");
    assert_eq!(normalise("const readonlyX = 1;\nx = 'readonly ';"), "const readonlyX = 1;\nx = 'readonly ';");
}
