//! One's member rewrite of the iOS bundle (`oneNativeMembers`): the port gives the output of One's own code for each
//! vector that `tools/one-link-set-vectors.mjs` wrote.
use std::path::Path;

#[test]
fn each_member_vector_gives_the_output_of_ones_rewrite() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = manifest.join("tests/fixture-ota/one-members-vectors.json");
    let vectors: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // The rewrite writes the import paths normalized, as Node's `resolve` does.
    let _fixture = ferrobase_build::fixture_lock::native_fixture();
    let one = manifest.join("../..").canonicalize().unwrap().join("e2e-native/fixture/node_modules/one");
    let shared = one.join("dist/esm/one-shared.native.js");
    assert!(shared.is_file(), "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in e2e-native/fixture/");
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 100, "the vectors file has {} cases", cases.len());
    assert!(cases.iter().filter(|c| c["output"].is_string()).count() >= 20, "too few rewritten cases");
    let texts =
        |value: &serde_json::Value| -> Vec<String> { value.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect() };
    let mut failed = Vec::new();
    for case in cases {
        let id = format!("/app/{}", case["file"].as_str().unwrap());
        let (output, mut escapes, imports) = ferrobase_build::one_members_rewrite_for_tests(&shared, case["code"].as_str().unwrap(), &id);
        // Each module that the rewrite imports is named in the new code.
        for import in &imports {
            assert!(output.as_ref().is_some_and(|code| code.contains(&format!("from \"{import}\""))), "{}: {import}", case["name"]);
        }
        let output = output.map(|code| code.replace(&one.display().to_string(), "<one>"));
        let mut wanted = texts(&case["escapes"]);
        // One reports the escapes in the order of its walk; the order of two walks of one tree is not a contract.
        escapes.sort();
        wanted.sort();
        let wanted_output = case["output"].as_str().map(String::from);
        if (output.as_ref(), &escapes) != (wanted_output.as_ref(), &wanted) {
            failed.push(format!("{}:\n  Rust {output:?} {escapes:?}\n  One  {wanted_output:?} {wanted:?}", case["name"]));
        }
    }
    assert!(failed.is_empty(), "{} of {} rewrite vectors differ from One:\n{}", failed.len(), cases.len(), failed.join("\n"));
}
