//! One's iOS link set: the port of One's analysis gives One's result for each vector that One's own code wrote
//! (`tools/one-link-set-vectors.mjs`), an iOS build records the set of its bundle in `native.json`, and the iOS
//! fingerprint has a line of the set: the binary's from `ios/one-link-set.json`, an update's from its bundle.
use crate::generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{
    BYTECODE_VERSION, BuildError, Bytecode, Cancel, IosLinkSet, LinkCatalog, LinkUsage, LinkedSet, NativeOptions, Platform, SdkManifest,
    build_native, check_linked, fingerprint, is_dom_component, update_fingerprint,
};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn vectors() -> serde_json::Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-ota/link-set-vectors.json");
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn texts(value: &serde_json::Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
}

#[test]
fn each_vector_gives_the_result_of_ones_analysis() {
    let vectors = vectors();
    let catalog = LinkCatalog::parse(&vectors["catalog"].to_string()).unwrap();
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 100, "the vectors file has {} cases", cases.len());
    // The guard of the patched plugin: a module whose member rewrite reports an escape counts every group.
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    let shared = fixture.join("node_modules/one/dist/esm/one-shared.native.js");
    assert!(shared.is_file(), "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in e2e-native/fixture/");
    // The member table of the same rewrite: a static read of a member that One's object resolves is safe.
    let resolves = ferrobase_build::one_members_resolves_for_tests(&shared);
    let names_one = |code: &str| {
        let quotes = ['\'', '"', '`'];
        quotes.iter().any(|a| quotes.iter().any(|b| code.contains(&format!("{a}one{b}"))))
    };
    let mut failed = Vec::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut usage = LinkUsage::default();
        let mut dom = false;
        for module in case["modules"].as_array().unwrap() {
            let id = format!("/app/{}", module["file"].as_str().unwrap());
            let code = module["code"].as_str().unwrap();
            if catalog.might_use_groups(code) {
                catalog.analyze_module(code, &id, &resolves, &mut usage);
            }
            if names_one(code) && !ferrobase_build::one_members_rewrite_for_tests(&shared, code, &id).1.is_empty() {
                usage.all = true;
            }
            dom |= is_dom_component(code, &id);
        }
        let mut groups = catalog.groups_for_usage(&usage);
        if dom && !groups.iter().any(|g| g == "web") {
            groups.push("web".to_string());
        }
        let found =
            (usage.all, usage.names.iter().cloned().collect::<Vec<_>>(), usage.keys.iter().cloned().collect::<Vec<_>>(), dom, groups);
        let wanted = (
            case["all"].as_bool().unwrap(),
            texts(&case["names"]),
            texts(&case["keys"]),
            case["dom"].as_bool().unwrap(),
            texts(&case["groups"]),
        );
        if found != wanted {
            failed.push(format!("{name}:\n  Rust {found:?}\n  One  {wanted:?}"));
        }
    }
    assert!(failed.is_empty(), "{} of {} vectors differ from One:\n{}", failed.len(), cases.len(), failed.join("\n"));
}

#[test]
fn each_sdk_vector_gives_the_frameworks_of_ones_scan() {
    let vectors = vectors();
    let sdk = SdkManifest::parse(&vectors["sdk"].to_string()).unwrap();
    let cases = vectors["frameworks"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let found: Vec<String> = sdk.frameworks_in(case["code"].as_str().unwrap()).into_iter().collect();
        assert_eq!(found, texts(&case["frameworks"]), "{}", case["name"]);
    }
}

fn set(groups: &[&str], frameworks: &[&str]) -> IosLinkSet {
    IosLinkSet::new(groups.iter().map(|g| (*g).to_string()), frameworks.iter().map(|f| (*f).to_string()))
}

#[test]
fn a_record_takes_an_update_whose_groups_and_frameworks_it_links() {
    let update = set(&["maps", "media"], &["AVKit"]);
    assert!(check_linked(&LinkedSet::All, &update).is_ok());
    assert!(check_linked(&LinkedSet::Set(set(&["maps", "media", "web"], &["AVKit", "MapKit"])), &update).is_ok());
    let error = check_linked(&LinkedSet::Set(set(&["maps"], &["AVKit"])), &update).unwrap_err();
    assert_eq!(error.code(), "ios_group_not_linked");
    assert!(error.to_string().contains("media") && error.to_string().contains("maps"), "{error}");
    let error = check_linked(&LinkedSet::Set(set(&["maps", "media"], &[])), &update).unwrap_err();
    assert_eq!(error.code(), "ios_group_not_linked");
    assert!(error.to_string().contains("AVKit"), "{error}");
    // The record's JSON form: "all", or the two lists.
    for record in [LinkedSet::All, LinkedSet::Set(update.clone())] {
        assert_eq!(LinkedSet::from_json(&record.to_json()).unwrap(), record);
    }
    assert_eq!(LinkedSet::All.to_json(), serde_json::json!("all"));
    for bad in [
        serde_json::json!("some"),
        serde_json::json!({"groups": "maps"}),
        serde_json::json!({"groups": [], "frameworks": [1]}),
        serde_json::json!({"groups": []}),
    ] {
        assert_eq!(LinkedSet::from_json(&bad).unwrap_err().code(), "ios_link_set_invalid", "{bad}");
    }
}

/// A generated app with its `node_modules` (the example's One, with its catalog) and a route that reads
/// `One.Location` (the group `maps`).
fn app() -> (tempfile::TempDir, PathBuf) {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    std::fs::write(
        app.join("app/place.tsx"),
        "import { One } from 'one'\n\nexport default function Place() {\n    return One.Location ? null : null\n}\n",
    )
    .unwrap();
    (work, app)
}

/// Writes the binary's link set, as `one prebuild --platform ios` writes it.
fn link(app: &Path, groups: &[&str]) {
    std::fs::create_dir_all(app.join("ios")).unwrap();
    let text = serde_json::to_string_pretty(&serde_json::json!({ "groups": groups, "frameworks": [] })).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), text + "\n").unwrap();
}

fn options(platform: Platform, fingerprint: Option<String>) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: fingerprint.map(ferrobase_build::NativeFingerprint::Given),
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

async fn build(app: &Path, platform: Platform, fingerprint: Option<String>) -> Result<ferrobase_build::NativeManifest, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    build_native(app, &out.path().join("native"), &options(platform, fingerprint)).await.map(|o| o.manifest)
}

fn write_route(app: &Path, file: &str, read: &str) {
    let text = format!("import {{ One }} from 'one'\n\nexport default function Route() {{\n    return {read} ? null : null\n}}\n");
    std::fs::write(app.join(file), text).unwrap();
}

/// The plain JavaScript of a build of `app` for `platform` (not minified).
async fn bundle_code(app: &Path, platform: Platform) -> String {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    build_native(app, &dir, &options(platform, None)).await.unwrap();
    std::fs::read_to_string(dir.join("bundle.js")).unwrap()
}

/// The text by which One's SDK bindings name a framework module (One's `ios-bindings/manifest.json`).
fn sdk_name(framework: &str) -> String {
    let manifest = repo_root().join("example/node_modules/one/ios-bindings/manifest.json");
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(manifest).unwrap()).unwrap();
    format!("{framework}_{}", manifest["generation"].as_str().unwrap())
}

/// One's member rewrite runs in the iOS bundle only, as in One's own build (`iosLinkSetPlugin`): the iOS bundle
/// imports the namespaces that the app reads, and One's object, with the SDK bindings of every other namespace, leaves
/// it (Rolldown puts the module of each read in place of the import, so no alias name is left). The Android bundle and
/// the web build keep One's object.
#[tokio::test]
async fn the_member_rewrite_runs_in_the_ios_bundle_only() {
    let (_work, app) = app();
    let print = sdk_name("PDFKit");
    let ios = bundle_code(&app, Platform::Ios).await;
    // `printPdf` is a function of One's print namespace, and `openSettings` a key of One's object.
    for gone in [print.as_str(), "printPdf", "openSettings: Open.openSettings"] {
        assert!(!ios.contains(gone), "the iOS bundle keeps {gone}, which the app does not read");
    }
    assert!(ios.contains("watchPosition"), "the iOS bundle lost the location namespace, which the app reads");
    let android = bundle_code(&app, Platform::Android).await;
    assert!(android.contains("printPdf"), "the Android bundle has no One object: it was rewritten");
    let out = ferrobase_testlog::private_tempdir();
    let web =
        ferrobase_build::build_web(&app, out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() }).await.unwrap();
    let scripts: Vec<String> =
        web.files.iter().filter(|f| f.ends_with(".js")).map(|f| std::fs::read_to_string(out.path().join(f)).unwrap()).collect();
    assert!(!scripts.is_empty());
    // The web build keeps One's object (One's web entry, `one-shared.mjs`).
    assert!(scripts.iter().any(|code| code.contains("openSettings")), "the web build lost One's object: it was rewritten");
}

/// A read that the rewrite cannot follow (an unknown member of One) leaves One's object in the bundle, and then
/// every framework of the bundle counts (One's rule).
#[tokio::test]
async fn an_escape_keeps_every_framework_of_the_bundle() {
    let (_work, app) = app();
    write_route(&app, "app/photo.tsx", "One.Camera");
    let frameworks = build(&app, Platform::Ios, None).await.unwrap().ios_link_set.unwrap().frameworks;
    for framework in ["PDFKit", "Network", "UIKit"] {
        assert!(frameworks.iter().any(|f| f == framework), "{framework} is not in {frameworks:?}");
    }
    assert!(bundle_code(&app, Platform::Ios).await.contains(&sdk_name("PDFKit")));
}

/// The SDK frameworks of an iOS bundle are those of the namespaces that the app reads (One's rule): none for the
/// generated app, which reads `One.Location`; those of One's print backend when a route reads `One.Print`.
#[tokio::test]
async fn the_sdk_frameworks_are_those_of_the_namespaces_that_the_app_reads() {
    let (_work, app) = app();
    assert_eq!(build(&app, Platform::Ios, None).await.unwrap().ios_link_set.unwrap().frameworks, Vec::<String>::new());
    write_route(&app, "app/print.tsx", "One.Print.printPdf");
    let frameworks = build(&app, Platform::Ios, None).await.unwrap().ios_link_set.unwrap().frameworks;
    for framework in ["PDFKit", "UIKit", "Foundation"] {
        assert!(frameworks.iter().any(|f| f == framework), "{framework} is not in {frameworks:?}");
    }
    assert!(!frameworks.iter().any(|f| f == "Network"), "the network namespace is not read: {frameworks:?}");
}

#[tokio::test]
async fn an_ios_build_records_the_link_set_of_its_bundle_and_android_has_none() {
    let (_work, app) = app();
    // No ios/one-link-set.json: a build without a fingerprint does not read it.
    let manifest = build(&app, Platform::Ios, None).await.unwrap();
    // The analysis read every module of the bundle (React Native, One's dependencies, the generated app) and found
    // the one group of the app.
    assert_eq!(manifest.ios_link_set, Some(set(&["maps"], &[])));
    write_route(&app, "app/audio.tsx", "One.Audio");
    assert_eq!(build(&app, Platform::Ios, None).await.unwrap().ios_link_set.unwrap().groups, ["maps", "media"]);
    assert_eq!(build(&app, Platform::Android, None).await.unwrap().ios_link_set, None);
}

#[tokio::test]
async fn two_bundles_with_other_groups_have_other_ios_fingerprints() {
    let (_work, app) = app();
    let maps = build(&app, Platform::Ios, None).await.unwrap().ios_link_set.unwrap();
    write_route(&app, "app/place.tsx", "One.Audio");
    let media = build(&app, Platform::Ios, None).await.unwrap().ios_link_set.unwrap();
    assert_eq!((maps.groups.clone(), media.groups.clone()), (vec!["maps".to_string()], vec!["media".to_string()]));
    let of = |set: &IosLinkSet| update_fingerprint(&app, Platform::Ios, BYTECODE_VERSION, set).unwrap();
    let (first, second) = (of(&maps), of(&media));
    assert_ne!(first.value, second.value);
    assert!(first.inputs.contains(&"ios-link-set groups=[\"maps\"] frameworks=[]".to_string()), "{:?}", first.inputs);
    // The binary that links maps has the value of the bundle that uses maps, and not that of the other bundle.
    link(&app, &["maps"]);
    assert_eq!(fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap().value, first.value);
    // Android has no link set: one value, and no line.
    let android = update_fingerprint(&app, Platform::Android, BYTECODE_VERSION, &media).unwrap();
    assert_eq!(android, fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap());
    assert!(!android.inputs.iter().any(|i| i.starts_with("ios-link-set")));
}

#[tokio::test]
async fn a_given_ios_fingerprint_must_be_the_value_of_the_native_tree_and_the_bundle() {
    let (_work, app) = app();
    link(&app, &["maps"]);
    let value = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap().value;
    let manifest = build(&app, Platform::Ios, Some(value.clone())).await.unwrap();
    assert_eq!(manifest.fingerprint.as_deref(), Some(value.as_str()));
    // A bundle that starts to use media is not an update of the binary that links maps.
    write_route(&app, "app/photo.tsx", "One.Audio");
    let error = build(&app, Platform::Ios, Some(value.clone())).await.unwrap_err();
    assert_eq!(error.code(), "fingerprint_mismatch", "{error}");
    let text = error.to_string();
    assert!(text.contains(&value) && text.contains("media"), "the error names the value and the set: {text}");
    let error = build(&app, Platform::Ios, Some("0123456789abcdef0123".into())).await.unwrap_err();
    assert_eq!(error.code(), "fingerprint_mismatch", "{error}");
}

#[test]
fn a_binary_fingerprint_needs_the_link_set_file() {
    let (_work, app) = app();
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "ios_link_set_missing", "{error}");
    assert!(error.to_string().contains("one prebuild --platform ios"), "{error}");
    // Android has no link set.
    fingerprint(&app, Platform::Android, BYTECODE_VERSION).unwrap();
    link(&app, &["maps", "teleport"]);
    let error = fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err();
    assert_eq!(error.code(), "ios_link_set_invalid", "{error}");
    assert!(error.to_string().contains("teleport"), "{error}");
    std::fs::write(app.join("ios/one-link-set.json"), "{ \"groups\": \"maps\" }").unwrap();
    assert_eq!(fingerprint(&app, Platform::Ios, BYTECODE_VERSION).unwrap_err().code(), "ios_link_set_invalid");
}
