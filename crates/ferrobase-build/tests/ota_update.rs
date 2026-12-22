//! The update id and the One.Updates manifest of a native bundle (spec `docs/specs/2026-12-07-build-5c-ota-design.md`,
//! sections 6 and 7). No `node_modules` and no compiler: the manifests are made in the test.
use std::collections::BTreeMap;
use std::path::Path;

use ferrobase_build::{
    FileEntry, ManifestError, NATIVE_FORMAT_VERSION, NativeManifest, UpdateError, asset_hash, check_update_fields, read_native_manifest,
    read_native_manifest_allowing, update_id, update_id_of, update_manifest, update_manifest_json,
};
use serde_json::Value;

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture-ota/ota-vectors.json");
const EXPECTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture-ota/manifest.expected.json");
const FINGERPRINT: &str = "5e9a21c0075632d98638";
const LAUNCH_SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const LOGO_SHA: &str = "3598ce6f965b2481fe26316c06b30950c46ac7f8e7229f104aa78f579997668d";
const Z_SHA: &str = "594e519ae499312b29433b7dd8a97ff068defcba9755b6d5d00e84c524d67b06";

fn vectors(group: &str) -> Vec<Value> {
    let all: Value = serde_json::from_str(&std::fs::read_to_string(VECTORS).unwrap()).unwrap();
    all[group].as_array().unwrap().clone()
}

fn entry(sha256: &str) -> FileEntry {
    FileEntry { bytes: 1, sha256: sha256.to_string() }
}

/// The fixed iOS bundle of the tests: `bundle.hbc` and two assets, in this insert order.
fn native(files: &[(&str, &str)]) -> NativeManifest {
    let mut map = BTreeMap::new();
    for (path, sha) in files {
        map.insert((*path).to_string(), entry(sha));
    }
    NativeManifest {
        bundle_id: "0351b02325de91f4a17a".to_string(),
        bytecode_version: Some(99),
        files: map,
        fingerprint: Some(FINGERPRINT.to_string()),
        format_version: NATIVE_FORMAT_VERSION,
        ios_link_set: Some(ferrobase_build::IosLinkSet::default()),
        launch: "bundle.hbc".to_string(),
        native_modules: Vec::new(),
        platform: "ios".to_string(),
    }
}

fn fixed() -> NativeManifest {
    native(&[("bundle.hbc", LAUNCH_SHA), ("assets/lib/logo.png", LOGO_SHA), ("assets/lib/z.png", Z_SHA)])
}

#[test]
fn the_vectors_have_their_ids() {
    let group = vectors("updateId");
    assert_eq!(group.len(), 8);
    for vector in &group {
        let assets: Vec<(&str, &str)> =
            vector["assets"].as_array().unwrap().iter().map(|a| (a["path"].as_str().unwrap(), a["hash"].as_str().unwrap())).collect();
        let id = update_id_of(vector["runtimeVersion"].as_str().unwrap(), vector["launchHash"].as_str().unwrap(), &assets);
        assert_eq!(id, vector["id"].as_str().unwrap(), "{}", vector["name"]);
    }
}

/// The verdict of a manifest of the vectors under the rules of the server: the field grammar
/// (`check_update_fields`), then the id, then the runtime version of the binary. A path that JSON cannot give as a
/// Rust string (a UTF-16 surrogate that is not one half of a pair) is refused by the JSON reader.
fn verdict(vector: &Value) -> &'static str {
    let mut paths = vec![];
    for asset in vector["assets"].as_array().unwrap() {
        let path = match asset.get("pathJson") {
            Some(json) => match serde_json::from_str::<String>(json.as_str().unwrap()) {
                Ok(path) => path,
                Err(_) => return "invalid-field",
            },
            None => asset["path"].as_str().unwrap().to_string(),
        };
        paths.push((path, asset["hash"].as_str().unwrap().to_string()));
    }
    let assets: Vec<(&str, &str)> = paths.iter().map(|(p, h)| (p.as_str(), h.as_str())).collect();
    let runtime = vector["runtimeVersion"].as_str().unwrap();
    let launch = vector["launchHash"].as_str().unwrap();
    if check_update_fields(runtime, launch, &assets).is_err() {
        return "invalid-field";
    }
    if update_id_of(runtime, launch, &assets) != vector["id"].as_str().unwrap() {
        return "wrong-id";
    }
    if runtime != vector["binaryRuntimeVersion"].as_str().unwrap() {
        return "other-runtime";
    }
    "ok"
}

#[test]
fn the_manifest_vectors_have_their_verdicts() {
    let group = vectors("manifest");
    assert!(group.len() >= 46, "{}", group.len());
    let mut seen = BTreeMap::new();
    for vector in &group {
        let want = vector["verdict"].as_str().unwrap();
        assert_eq!(verdict(vector), want, "{}", vector["name"]);
        *seen.entry(want).or_insert(0) += 1;
    }
    for kind in ["ok", "invalid-field", "wrong-id", "other-runtime"] {
        assert!(seen.get(kind).is_some_and(|n| *n > 0), "no vector of {kind}: {seen:?}");
    }
}

#[test]
fn the_id_changes_with_each_part() {
    let base = update_id(&fixed()).unwrap();
    // The vector `two-assets` of ota-vectors.json is this bundle.
    assert_eq!(base, "f8f27d28fa97622f8112b05628a1a991");
    let mut other = fixed();
    other.fingerprint = Some("5e9a21c0075632d98639".to_string());
    assert_ne!(update_id(&other).unwrap(), base);
    let changed = native(&[("bundle.hbc", LOGO_SHA), ("assets/lib/logo.png", LOGO_SHA), ("assets/lib/z.png", Z_SHA)]);
    assert_ne!(update_id(&changed).unwrap(), base);
    let changed = native(&[("bundle.hbc", LAUNCH_SHA), ("assets/lib/logo.png", Z_SHA), ("assets/lib/z.png", Z_SHA)]);
    assert_ne!(update_id(&changed).unwrap(), base);
    let changed = native(&[("bundle.hbc", LAUNCH_SHA), ("assets/lib/logo2.png", LOGO_SHA), ("assets/lib/z.png", Z_SHA)]);
    assert_ne!(update_id(&changed).unwrap(), base);
    let reordered = native(&[("assets/lib/z.png", Z_SHA), ("bundle.hbc", LAUNCH_SHA), ("assets/lib/logo.png", LOGO_SHA)]);
    assert_eq!(update_id(&reordered).unwrap(), base);
}

#[test]
fn asset_hash_is_base64url_of_the_bytes() {
    assert_eq!(asset_hash(LAUNCH_SHA).as_deref(), Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
    let ones = asset_hash(&"f".repeat(64)).unwrap();
    assert_eq!(ones, format!("{}8", "_".repeat(42)));
    assert_eq!(ones.len(), 43);
    assert_eq!(asset_hash(LOGO_SHA).as_deref(), Some("NZjOb5ZbJIH-JjFsBrMJUMRqx_jnIp8QSqePV5mXZo0"));
    assert_eq!(asset_hash(&format!("{}g", "0".repeat(63))), None);
    assert_eq!(asset_hash(&"0".repeat(63)), None);
    assert_eq!(asset_hash(&"A".repeat(64)), None, "upper-case hex is no sha256 of native.json");
}

#[test]
fn the_manifest_is_the_expected_bytes() {
    let json = update_manifest_json(&update_manifest(&fixed()).unwrap());
    if std::env::var_os("FERROBASE_WRITE_EXPECTED").is_some() {
        std::fs::write(EXPECTED, &json).unwrap();
        panic!("written; run again");
    }
    let expected = std::fs::read_to_string(EXPECTED).unwrap();
    assert_eq!(json, expected);
    assert!(!json.ends_with('\n'));
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["id"], "f8f27d28fa97622f8112b05628a1a991");
    assert_eq!(value["launchAsset"]["path"], "main.jsbundle");
    assert_eq!(value["assets"][0]["url"], "assets/NZjOb5ZbJIH-JjFsBrMJUMRqx_jnIp8QSqePV5mXZo0");
}

/// One plain JavaScript build output, written by the test in `dir`: the files and a `native.json` of the public types.
fn write_plain_js_output(dir: &Path) {
    use sha2::{Digest, Sha256};
    let mut files = BTreeMap::new();
    for (path, bytes) in [("bundle.js", &b"console.log(1)\n"[..]), ("assets/lib/logo.png", b"png"), ("assets/a b/c.png", b"other")] {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        let sha = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
        files.insert(path.to_string(), FileEntry { bytes: bytes.len() as u64, sha256: sha });
    }
    let manifest = NativeManifest {
        bundle_id: "0351b02325de91f4a17a".to_string(),
        bytecode_version: None,
        files,
        fingerprint: Some(FINGERPRINT.to_string()),
        format_version: NATIVE_FORMAT_VERSION,
        ios_link_set: None,
        launch: "bundle.js".to_string(),
        native_modules: Vec::new(),
        platform: "android".to_string(),
    };
    std::fs::write(dir.join("native.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
}

#[test]
fn the_manifest_is_the_same_for_two_directories() {
    let work = ferrobase_testlog::private_tempdir();
    let (one, two) = (work.path().join("one"), work.path().join("two/deeper"));
    write_plain_js_output(&one);
    write_plain_js_output(&two);
    let first = update_manifest_json(&update_manifest(&read_native_manifest(&one).unwrap()).unwrap());
    let second = update_manifest_json(&update_manifest(&read_native_manifest(&two).unwrap()).unwrap());
    assert_eq!(first, second);
}

#[test]
fn a_plain_js_manifest_has_no_bytecode_version() {
    let work = ferrobase_testlog::private_tempdir();
    write_plain_js_output(work.path());
    let json = update_manifest_json(&update_manifest(&read_native_manifest(work.path()).unwrap()).unwrap());
    assert!(!json.contains("bytecodeVersion"), "{json}");
    assert!(!json.contains("null"), "{json}");
    let value: Value = serde_json::from_str(&json).unwrap();
    // The assets are sorted by the bytes of the path; the launch file is not one of them.
    let paths: Vec<&str> = value["assets"].as_array().unwrap().iter().map(|a| a["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["assets/a b/c.png", "assets/lib/logo.png"]);
}

#[test]
fn a_bundle_with_no_fingerprint_is_refused() {
    let mut manifest = fixed();
    manifest.fingerprint = None;
    let error = update_manifest(&manifest).unwrap_err();
    assert_eq!(error, UpdateError::NoFingerprint);
    assert_eq!(error.code(), "ota_no_fingerprint");
    assert_eq!(update_id(&manifest).unwrap_err().code(), "ota_no_fingerprint");
}

#[test]
fn a_path_with_a_control_character_is_refused() {
    for path in ["assets/a\u{7}.png", "assets/a\u{7f}.png", "assets/a\nb.png"] {
        let manifest = native(&[("bundle.hbc", LAUNCH_SHA), (path, LOGO_SHA)]);
        let error = update_manifest(&manifest).unwrap_err();
        assert_eq!(error, UpdateError::ControlCharacter { path: path.to_string() });
        assert_eq!(error.code(), "ota_bundle_invalid");
    }
    let manifest = native(&[("bundle.hbc", LAUNCH_SHA), ("assets/x.png", "not hex")]);
    let error = update_manifest(&manifest).unwrap_err();
    assert_eq!(error, UpdateError::BadHash { path: "assets/x.png".to_string() });
    assert_eq!(error.code(), "ota_bundle_invalid");
}

/// Two assets with one path, one path in two Unicode normal forms (NFC and NFD), and an asset at the launch path are
/// refused: the phone stages each file by its path, so two of them would be one file.
#[test]
fn two_assets_with_one_path_are_refused() {
    let hash = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";
    let pairs = |paths: &[&'static str]| -> Vec<(&'static str, &'static str)> { paths.iter().map(|path| (*path, hash)).collect() };
    check_update_fields(FINGERPRINT, hash, &pairs(&["assets/a.png", "assets/b.png"])).unwrap();
    for paths in [
        &["assets/a.png", "assets/a.png"][..],
        &["assets/caf\u{e9}.png", "assets/cafe\u{301}.png"][..],
        &["assets/\u{212b}.png", "assets/\u{c5}.png"][..],
        &["main.jsbundle"][..],
        // A file path that is a directory of another path: one of the two cannot be staged.
        &["assets/x", "assets/x/y.png"][..],
        &["assets/x/y.png", "assets/x"][..],
        &["main.jsbundle/x.png"][..],
    ] {
        let error = check_update_fields(FINGERPRINT, hash, &pairs(paths)).unwrap_err();
        assert_eq!(error.code(), "ota_bundle_invalid", "{paths:?}: {error}");
        assert!(matches!(error, UpdateError::DuplicatePath { .. }), "{paths:?}: {error:?}");
    }
    // Through native.json: the two forms of one name are two keys there.
    let manifest = native(&[("bundle.hbc", LAUNCH_SHA), ("assets/caf\u{e9}.png", LOGO_SHA), ("assets/cafe\u{301}.png", Z_SHA)]);
    assert!(matches!(update_manifest(&manifest), Err(UpdateError::DuplicatePath { .. })));
}

/// The extra names are plain names of the directory: a name with a slash or a backslash is refused, and so is a
/// directory of an extra name, or a file whose name has a backslash.
#[test]
fn an_extra_name_is_a_plain_file_name() {
    let work = ferrobase_testlog::private_tempdir();
    let dir = work.path();
    write_plain_js_output(dir);
    for extra in ["assets/manifest.json", "a\\manifest.json", "", ".", ".."] {
        let refused = read_native_manifest_allowing(dir, &[extra]);
        assert!(matches!(refused, Err(ManifestError::Invalid { .. })), "{extra:?}: {refused:?}");
    }
    std::fs::create_dir(dir.join("manifest.json")).unwrap();
    let refused = read_native_manifest_allowing(dir, &["manifest.json"]);
    assert!(matches!(refused, Err(ManifestError::NotAFile { .. })), "{refused:?}");
    std::fs::remove_dir(dir.join("manifest.json")).unwrap();
    std::fs::write(dir.join("assets\\x.png"), "x").unwrap();
    let refused = read_native_manifest_allowing(dir, &["manifest.json"]);
    assert!(matches!(refused, Err(ManifestError::Unlisted { .. })), "{refused:?}");
}

#[test]
fn an_extra_file_is_permitted_only_by_name() {
    let work = ferrobase_testlog::private_tempdir();
    let dir = work.path();
    write_plain_js_output(dir);
    std::fs::write(dir.join("manifest.json"), "{}").unwrap();
    assert!(matches!(read_native_manifest(dir), Err(ManifestError::Unlisted { .. })), "{:?}", read_native_manifest(dir));
    let manifest = read_native_manifest_allowing(dir, &["manifest.json"]).unwrap();
    assert_eq!(manifest.launch, "bundle.js");
    std::fs::remove_file(dir.join("manifest.json")).unwrap();
    std::fs::write(dir.join("assets/manifest.json"), "{}").unwrap();
    let refused = read_native_manifest_allowing(dir, &["manifest.json"]);
    assert!(matches!(refused, Err(ManifestError::Unlisted { .. })), "{refused:?}");
}
