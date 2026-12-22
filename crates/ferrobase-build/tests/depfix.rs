//! Three of One's `node_modules` patches, carried as in-memory transforms, and the drift check against
//! One's own patch list.
use crate::generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, Bytecode, Cancel, NativeOptions, Platform, build_native, depfix_for_tests, one_patch_drift};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};

/// The reviewed list of One's patches.
const LOCK: &str = include_str!("../src/depfix/one-dep-patches.lock");

const MAPS: &str = "/app/node_modules/react-native-maps/src/MapMarker.tsx";
const RNW: &str = "/app/node_modules/react-native-web/dist/index.js";

/// The anchor of `src/getShadowNodeFromRef.ts` in react-native-gesture-handler 3.5.0.
const RNGH_SRC_ANCHOR: &str = "export function getShadowNodeFromRef(ref: any) {
  const hostInstance = isAlreadyHostInstance
    ? ref
    : findHostInstance_DEPRECATED(ref);

  // @ts-ignore Fabric
  return getInternalInstanceHandleFromPublicInstance(hostInstance).stateNode
    .node;
}
";

/// The anchor of `lib/module/getShadowNodeFromRef.js` in react-native-gesture-handler 3.5.0.
const RNGH_LIB_ANCHOR: &str = "export function getShadowNodeFromRef(ref) {
  const hostInstance = isAlreadyHostInstance ? ref : findHostInstance_DEPRECATED(ref);

  // @ts-ignore Fabric
  return getInternalInstanceHandleFromPublicInstance(hostInstance).stateNode.node;
}
";

fn native(id: &str, code: &str) -> Result<Option<String>, BuildError> {
    depfix_for_tests(true, id, code)
}

fn web(id: &str, code: &str) -> Result<Option<String>, BuildError> {
    depfix_for_tests(false, id, code)
}

#[test]
fn maps_field_becomes_a_declare() {
    let code = "class MapMarker {\n  getNativeComponent!: () => X;\n  render() {}\n}\n";
    let expected = "class MapMarker {\n  declare getNativeComponent: () => X;\n  render() {}\n}\n";
    assert_eq!(native(MAPS, code).unwrap().as_deref(), Some(expected));
    assert_eq!(web(MAPS, code).unwrap().as_deref(), Some(expected));
    let all = "  context!: A;\n\tgetMapManagerCommand!: B;\n    getUIManagerCommand!: C;\n  other!: D;\n";
    assert_eq!(
        native(MAPS, all).unwrap().as_deref(),
        Some("  declare context: A;\n\tdeclare getMapManagerCommand: B;\n    declare getUIManagerCommand: C;\n  other!: D;\n")
    );
}

#[test]
fn maps_file_with_no_field_is_unchanged() {
    let code = "export const a = 1;\n  declare getNativeComponent: () => X;\n";
    assert_eq!(native(MAPS, code).unwrap(), None);
    assert_eq!(web(MAPS, code).unwrap(), None);
    // Only `src/*.tsx` of react-native-maps.
    assert_eq!(native("/app/node_modules/react-native-maps/lib/MapMarker.js", "  context!: A;\n").unwrap(), None);
    assert_eq!(native("/app/src/MapMarker.tsx", "  context!: A;\n").unwrap(), None);
}

#[test]
fn maps_file_below_src_is_unchanged() {
    // One's glob `src/*.tsx` matches only the files directly in `src/`.
    let code = "  context!: A;\n";
    assert_eq!(native("/app/node_modules/react-native-maps/src/sub/MapMarker.tsx", code).unwrap(), None);
    assert_eq!(web("/app/node_modules/react-native-maps/src/sub/MapMarker.tsx", code).unwrap(), None);
    assert!(native("/app/node_modules/react-native-maps/src/MapMarker.tsx", code).unwrap().is_some());
}

/// A react-native-gesture-handler package directory with `package_json` as its `package.json` (none
/// when `None`), and a `lib/module/package.json` with no name, as the real package has. Gives the
/// directory and the ids of its `src` and `lib` files.
fn gesture_package(package_json: Option<&str>) -> (tempfile::TempDir, String, String) {
    let work = ferrobase_testlog::private_tempdir();
    let root = work.path().join("app/node_modules/react-native-gesture-handler");
    std::fs::create_dir_all(root.join("lib/module")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("lib/module/package.json"), "{\"type\": \"module\"}").unwrap();
    if let Some(text) = package_json {
        std::fs::write(root.join("package.json"), text).unwrap();
    }
    let id = |file: &str| root.join(file).display().to_string();
    let (src, lib) = (id("src/getShadowNodeFromRef.ts"), id("lib/module/getShadowNodeFromRef.js"));
    (work, src, lib)
}

fn gesture_version(version: &str) -> (tempfile::TempDir, String, String) {
    gesture_package(Some(&format!("{{\"name\": \"react-native-gesture-handler\", \"version\": \"{version}\"}}")))
}

#[test]
fn gesture_handler_gets_the_null_guard() {
    let (_work, src_id, lib_id) = gesture_version("3.5.0");
    let src = native(&src_id, RNGH_SRC_ANCHOR).unwrap().expect("the src file is patched");
    let lib = native(&lib_id, RNGH_LIB_ANCHOR).unwrap().expect("the lib file is patched");
    for out in [&src, &lib] {
        assert!(out.contains("if (hostInstance === null || hostInstance === undefined) {\n    return null;\n  }"), "{out}");
        assert!(out.contains("if (internalHandle === null || internalHandle === undefined) {"), "{out}");
        assert!(out.contains("return internalHandle.stateNode?.node ?? null;\n}\n"), "{out}");
        assert!(!out.contains("// @ts-ignore Fabric"), "{out}");
    }
    assert!(src.starts_with("export function getShadowNodeFromRef(ref: any) {\n  const hostInstance = isAlreadyHostInstance\n    ? ref\n    : findHostInstance_DEPRECATED(ref);\n  if"));
    assert!(lib.starts_with(
        "export function getShadowNodeFromRef(ref) {\n  const hostInstance = isAlreadyHostInstance ? ref : findHostInstance_DEPRECATED(ref);\n  if"
    ));
    // Other files of the package are not touched.
    assert_eq!(native("/app/node_modules/react-native-gesture-handler/src/index.ts", "export {}\n").unwrap(), None);
}

/// A `getShadowNodeFromRef` with neither the anchor nor One's patched form.
const OTHER_TEXT: &str = "export function getShadowNodeFromRef(ref) {\n  return ref;\n}\n";

#[test]
fn gesture_handler_without_its_anchor_fails_the_build() {
    let (_work, src_id, lib_id) = gesture_version("3.0.0");
    for id in [&src_id, &lib_id] {
        let error = native(id, OTHER_TEXT).unwrap_err();
        match &error {
            BuildError::StalePatch { patch, file } => {
                assert_eq!(*patch, "react-native-gesture-handler");
                assert!(file.starts_with("node_modules/react-native-gesture-handler/"), "{file}");
            }
            other => panic!("expected StalePatch, got {other:?}"),
        }
        assert_eq!(error.code(), "stale_patch");
        let diagnostics = error.diagnostics();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "stale_patch");
        assert!(diagnostics[0].file.as_deref().is_some_and(|f| f.starts_with("node_modules/")), "{diagnostics:?}");
    }
}

#[test]
fn gesture_handler_patched_on_disk_by_one_is_unchanged() {
    // A machine that ran a One command has the patched file in node_modules.
    let (_work, src_id, lib_id) = gesture_version("3.5.0");
    let patched = native(&src_id, RNGH_SRC_ANCHOR).unwrap().unwrap();
    assert_eq!(native(&src_id, &patched).unwrap(), None);
    let patched = native(&lib_id, RNGH_LIB_ANCHOR).unwrap().unwrap();
    assert_eq!(native(&lib_id, &patched).unwrap(), None);
}

#[test]
fn gesture_handler_below_3_is_not_patched() {
    // One's rule is `>=3.0.0`, checked with `semver.satisfies`: a range that names no prerelease
    // leaves every prerelease out.
    for version in ["2.28.0", "1.0.0", "3.0.0-rc.1", "3.0.1-beta.2"] {
        let (_work, src_id, lib_id) = gesture_version(version);
        for id in [&src_id, &lib_id] {
            assert_eq!(native(id, OTHER_TEXT).unwrap(), None, "{version}");
            assert_eq!(native(id, RNGH_SRC_ANCHOR).unwrap(), None, "{version}");
        }
    }
    for version in ["3.0.0", "3.5.0", "4.1.2", "3.2.0+build.5"] {
        let (_work, src_id, _) = gesture_version(version);
        assert!(native(&src_id, RNGH_SRC_ANCHOR).unwrap().is_some(), "{version}");
    }
}

#[test]
fn gesture_handler_with_no_readable_version_fails_with_its_package_file() {
    let cases = [
        Some("{\"name\": \"react-native-gesture-handler\"}"),
        Some("{\"name\": \"react-native-gesture-handler\", \"version\": \"three\"}"),
        Some("{\"name\": \"react-native-gesture-handler\", \"version\": \"3.0\"}"),
        Some("{\"name\": \"react-native-gesture-handler\", \"version\": 3}"),
        Some("not json"),
        None,
    ];
    for case in cases {
        let (_work, src_id, _) = gesture_package(case);
        let error = native(&src_id, RNGH_SRC_ANCHOR).unwrap_err();
        match &error {
            BuildError::PatchPackage { file, reason } => {
                assert_eq!(file, "node_modules/react-native-gesture-handler/package.json", "{case:?}");
                assert!(!reason.is_empty());
            }
            other => panic!("expected PatchPackage for {case:?}, got {other:?}"),
        }
        assert_eq!(error.code(), "patch_package");
        assert_eq!(error.diagnostics()[0].file.as_deref(), Some("node_modules/react-native-gesture-handler/package.json"));
    }
}

#[test]
fn react_native_web_gets_the_export_once() {
    let code = "export { default as View } from './exports/View';\n";
    let once = web(RNW, code).unwrap().expect("the export is added");
    assert_eq!(once.matches("unstable_batchedUpdates").count(), 1, "{once}");
    assert!(once.ends_with("\nexport { unstable_batchedUpdates } from 'react-dom';\n"), "{once}");
    assert_eq!(web(RNW, &once).unwrap(), None, "a second pass adds nothing");
}

#[test]
fn native_target_does_not_patch_react_native_web() {
    assert_eq!(native(RNW, "export {};\n").unwrap(), None);
}

#[test]
fn web_target_does_not_patch_gesture_handler() {
    let (_work, src_id, lib_id) = gesture_version("3.5.0");
    assert_eq!(web(&src_id, RNGH_SRC_ANCHOR).unwrap(), None);
    assert_eq!(web(&lib_id, "no anchor\n").unwrap(), None);
    // The web build reads no package file for this patch.
    let (_work, src_id, _) = gesture_package(None);
    assert_eq!(web(&src_id, RNGH_SRC_ANCHOR).unwrap(), None);
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// One's `builtInDepPatches.ts`, from the `vxrn` that `example`'s `one` uses: `one`'s own
/// `node_modules/vxrn`, else the `vxrn` beside the real directory of `one` (pnpm's layout).
fn one_patch_list() -> String {
    let link = repo_root().join("example/node_modules/one");
    let one = std::fs::canonicalize(&link)
        .unwrap_or_else(|e| panic!("cannot find {} ({e}); run `pnpm install --frozen-lockfile` in example/", link.display()));
    let candidates = [one.join("node_modules/vxrn"), one.parent().unwrap().join("vxrn")];
    let vxrn = candidates
        .iter()
        .find(|dir| dir.join("package.json").is_file())
        .unwrap_or_else(|| panic!("no vxrn package beside {}; run `pnpm install --frozen-lockfile` in example/", one.display()));
    let file = vxrn.join("src/patches/builtInDepPatches.ts");
    std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("cannot read {} ({e})", file.display()))
}

#[test]
fn one_patch_list_is_the_reviewed_one() {
    let list = one_patch_list();
    assert_eq!(list.lines().filter(|line| *line == "  {").count(), 13, "One's list has 13 entries");
    assert_eq!(LOCK.lines().filter(|line| !line.starts_with('#') && !line.is_empty()).count(), 13);
    let drift = one_patch_drift(&list, LOCK);
    assert!(drift.is_empty(), "One's patch list changed; review each entry, then update depfix.rs and the lock:\n{}", drift.join("\n"));
}

#[test]
fn drift_reports_a_new_a_removed_and_a_changed_entry() {
    let list = one_patch_list();
    // Change the maps entry.
    let changed = list.replacen("getUIManagerCommand)!:", "getUIManagerCommand|other)!:", 1);
    assert_ne!(changed, list);
    // Remove the qrcode entry: from its `  {` line to the next one.
    let start = changed.find("  {\n    module: 'qrcode',").expect("the qrcode entry");
    let end = start + 4 + changed[start + 4..].find("\n  {\n").expect("an entry after qrcode") + 1;
    let mut edited = format!("{}{}", &changed[..start], &changed[end..]);
    // Add an entry before the end of the array.
    let close = edited.rfind("\n]").expect("the end of the array");
    edited.insert_str(close + 1, "  {\n    module: 'react-native-new-thing',\n    patchFiles: { 'x.js': ['jsx'] },\n  },\n");
    let mut drift = one_patch_drift(&edited, LOCK);
    drift.sort();
    assert_eq!(
        drift,
        vec![
            "CHANGED in One: react-native-maps".to_string(),
            "NEW in One: react-native-new-thing (4 lines)".to_string(),
            "REMOVED by One: qrcode".to_string(),
        ]
    );
}

#[test]
fn drift_counts_a_second_entry_of_one_module_and_an_empty_list() {
    let list = one_patch_list();
    let close = list.rfind("\n]").expect("the end of the array");
    let mut twice = list.clone();
    twice.insert_str(close + 1, "  {\n    module: 'qrcode',\n    patchFiles: { 'x.js': ['jsx'] },\n  },\n");
    assert_eq!(one_patch_drift(&twice, LOCK), vec!["NEW in One: qrcode (2) (4 lines)".to_string()]);
    // A file with no entries (moved or rewritten) shows every reviewed entry as removed.
    assert_eq!(one_patch_drift("export const builtInDepPatches = []\n", LOCK).len(), 13);
}

/// A generated app with its `node_modules`, in a new temporary directory.
fn app() -> (tempfile::TempDir, PathBuf) {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    (work, app)
}

fn options() -> NativeOptions {
    NativeOptions {
        platform: Platform::Ios,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// The plain JavaScript of the native bundle of `app`: `bundle.js` of a build into a new directory.
async fn bundle(app: &Path, options: &NativeOptions) -> Result<String, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    build_native(app, &dir, options).await?;
    Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap())
}

/// A stand-in react-native-gesture-handler of `version` whose `src/getShadowNodeFromRef.ts` is
/// `source`, and a route that calls the function.
fn add_gesture_handler(app: &Path, version: &str, source: &str) {
    let root = app.join("node_modules/react-native-gesture-handler");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("package.json"),
        format!("{{\"name\": \"react-native-gesture-handler\", \"version\": \"{version}\", \"main\": \"lib/module/getShadowNodeFromRef.js\", \"react-native\": \"src/getShadowNodeFromRef.ts\"}}"),
    )
    .unwrap();
    let source = format!(
        "const isAlreadyHostInstance = false;\ndeclare function findHostInstance_DEPRECATED(ref: any): any;\ndeclare function getInternalInstanceHandleFromPublicInstance(ref: any): any;\n{source}"
    );
    std::fs::write(root.join("src/getShadowNodeFromRef.ts"), source).unwrap();
    std::fs::write(
        app.join("app/gesture.tsx"),
        "import { getShadowNodeFromRef } from 'react-native-gesture-handler'\n\nexport default function Gesture() { return String(getShadowNodeFromRef(null)) }\n",
    )
    .unwrap();
}

#[tokio::test]
async fn bundle_with_gesture_handler_has_the_null_guard() {
    let (_work, app) = app();
    add_gesture_handler(&app, "3.5.0", RNGH_SRC_ANCHOR);
    let code = bundle(&app, &options()).await.unwrap();
    assert!(code.contains("function getShadowNodeFromRef("), "the function is not in the bundle");
    assert!(code.contains("internalHandle === null"), "the guard is not in the bundle");
}

#[tokio::test]
async fn bundle_with_gesture_handler_2_and_other_text_builds_unpatched() {
    let (_work, app) = app();
    add_gesture_handler(&app, "2.28.0", "export function getShadowNodeFromRef(ref: any) {\n  return 'MARKER_RNGH_2:' + ref;\n}\n");
    let code = bundle(&app, &options()).await.unwrap();
    assert!(code.contains("MARKER_RNGH_2:"), "the function is not in the bundle");
    assert!(!code.contains("internalHandle"));
}

#[tokio::test]
async fn bundle_with_a_stale_gesture_handler_fails_with_the_file() {
    let (_work, app) = app();
    add_gesture_handler(&app, "3.5.0", "export function getShadowNodeFromRef(ref: any) {\n  return ref;\n}\n");
    let error = bundle(&app, &options()).await.unwrap_err();
    match &error {
        BuildError::StalePatch { patch, file } => {
            assert_eq!(*patch, "react-native-gesture-handler");
            assert_eq!(file, "node_modules/react-native-gesture-handler/src/getShadowNodeFromRef.ts");
        }
        other => panic!("expected StalePatch, got {other:?}"),
    }
}

#[tokio::test]
async fn web_build_gets_the_react_native_web_export_and_writes_nothing_to_node_modules() {
    let app = ferrobase_testlog::private_tempdir();
    let write = |relative: &str, text: &str| {
        let file = app.path().join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("package.json", "{\"name\": \"tiny\"}");
    write("node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write("node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write("node_modules/react-dom/package.json", "{\"name\": \"react-dom\", \"main\": \"index.js\"}");
    write("node_modules/react-dom/index.js", "export function unstable_batchedUpdates(fn) { return 'MARKER_BATCHED_' + fn() }\n");
    write("node_modules/react-native-web/package.json", "{\"name\": \"react-native-web\", \"module\": \"dist/index.js\"}");
    write("node_modules/react-native-web/dist/index.js", "export const View = 'View';\n");
    write(
        "app/index.tsx",
        "import { unstable_batchedUpdates, View } from 'react-native-web'\nexport default function Page() { return unstable_batchedUpdates(() => View) }\n",
    );
    let index = app.path().join("node_modules/react-native-web/dist/index.js");
    let before = std::fs::read(&index).unwrap();
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    assert!(!output.warnings.iter().any(|w| w.code == "missing_export"), "{:?}", output.warnings);
    let bundle: String = output
        .files
        .iter()
        .filter(|file| file.ends_with(".js"))
        .map(|file| std::fs::read_to_string(out.path().join(file)).unwrap())
        .collect();
    assert!(bundle.contains("MARKER_BATCHED_"), "react-dom's function is not in the bundle");
    assert_eq!(std::fs::read(&index).unwrap(), before, "the patch wrote to node_modules");
}

#[tokio::test]
async fn bundle_with_maps_has_no_field_that_hides_the_method() {
    let (_work, app) = app();
    let root = app.join("node_modules/react-native-maps");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("package.json"),
        "{\"name\": \"react-native-maps\", \"version\": \"1.29.11\", \"main\": \"src/MapView.tsx\", \"react-native\": \"src/MapView.tsx\"}",
    )
    .unwrap();
    std::fs::write(
        root.join("src/MapView.tsx"),
        "import * as React from 'react';\n\nexport default class MapView extends React.Component<{}> {\n  context!: unknown;\n  getNativeComponent!: () => unknown;\n  getMapManagerCommand!: (name: string) => unknown;\n  getUIManagerCommand!: (name: string) => unknown;\n  notPatched!: () => unknown;\n  render() {\n    return 'MARKER_MAP_VIEW';\n  }\n}\n",
    )
    .unwrap();
    let source = std::fs::read(root.join("src/MapView.tsx")).unwrap();
    std::fs::write(
        app.join("app/maps.tsx"),
        "import MapView from 'react-native-maps'\n\nexport default function Maps() { return <MapView /> }\n",
    )
    .unwrap();
    let code = bundle(&app, &options()).await.unwrap();
    assert!(code.contains("MARKER_MAP_VIEW"), "the map component is not in the bundle");
    // The field that the patch does not name proves that the build gives a `!:` field an instance property.
    assert!(code.contains("_defineProperty(this, \"notPatched\""), "the build does not define fields; the check proves nothing");
    for name in ["context", "getNativeComponent", "getMapManagerCommand", "getUIManagerCommand"] {
        assert!(!code.contains(&format!("_defineProperty(this, \"{name}\"")), "{name} is an instance field");
    }
    assert_eq!(std::fs::read(root.join("src/MapView.tsx")).unwrap(), source, "the patch wrote to node_modules");
}
