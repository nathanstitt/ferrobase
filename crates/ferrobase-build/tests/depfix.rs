//! Three of One's `node_modules` patches, carried as in-memory transforms, and the drift check against
//! One's own patch list.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, Cancel, NativeOptions, Platform, bundle_native_for_tests, depfix_for_tests, one_patch_drift};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};

/// The reviewed list of One's patches.
const LOCK: &str = include_str!("../src/depfix/one-dep-patches.lock");

const MAPS: &str = "/app/node_modules/react-native-maps/src/MapMarker.tsx";
const RNGH_SRC: &str = "/app/node_modules/react-native-gesture-handler/src/getShadowNodeFromRef.ts";
const RNGH_LIB: &str = "/app/node_modules/react-native-gesture-handler/lib/module/getShadowNodeFromRef.js";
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
fn gesture_handler_gets_the_null_guard() {
    let src = native(RNGH_SRC, RNGH_SRC_ANCHOR).unwrap().expect("the src file is patched");
    let lib = native(RNGH_LIB, RNGH_LIB_ANCHOR).unwrap().expect("the lib file is patched");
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

#[test]
fn gesture_handler_without_its_anchor_fails_the_build() {
    let code = "export function getShadowNodeFromRef(ref) {\n  return ref;\n}\n";
    for id in [RNGH_SRC, RNGH_LIB] {
        let error = native(id, code).unwrap_err();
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
    let patched = native(RNGH_SRC, RNGH_SRC_ANCHOR).unwrap().unwrap();
    assert_eq!(native(RNGH_SRC, &patched).unwrap(), None);
    let patched = native(RNGH_LIB, RNGH_LIB_ANCHOR).unwrap().unwrap();
    assert_eq!(native(RNGH_LIB, &patched).unwrap(), None);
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
    assert_eq!(web(RNGH_SRC, RNGH_SRC_ANCHOR).unwrap(), None);
    assert_eq!(web(RNGH_LIB, "no anchor\n").unwrap(), None);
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
    let work = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    (work, app)
}

fn options() -> NativeOptions {
    NativeOptions { platform: Platform::Ios, minify: false, env: ferrobase_build::BuildEnv::new(), cancel: Cancel::new() }
}

/// A stand-in react-native-gesture-handler whose `src/getShadowNodeFromRef.ts` is `source`, and a
/// route that calls the function.
fn add_gesture_handler(app: &Path, source: &str) {
    let root = app.join("node_modules/react-native-gesture-handler");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("package.json"),
        "{\"name\": \"react-native-gesture-handler\", \"version\": \"3.5.0\", \"main\": \"lib/module/getShadowNodeFromRef.js\", \"react-native\": \"src/getShadowNodeFromRef.ts\"}",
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
    add_gesture_handler(&app, RNGH_SRC_ANCHOR);
    let code = bundle_native_for_tests(&app, &options()).await.unwrap();
    assert!(code.contains("function getShadowNodeFromRef("), "the function is not in the bundle");
    assert!(code.contains("internalHandle === null"), "the guard is not in the bundle");
}

#[tokio::test]
async fn bundle_with_a_stale_gesture_handler_fails_with_the_file() {
    let (_work, app) = app();
    add_gesture_handler(&app, "export function getShadowNodeFromRef(ref: any) {\n  return ref;\n}\n");
    let error = bundle_native_for_tests(&app, &options()).await.unwrap_err();
    match &error {
        BuildError::StalePatch { patch, file } => {
            assert_eq!(*patch, "react-native-gesture-handler");
            assert_eq!(file, "node_modules/react-native-gesture-handler/src/getShadowNodeFromRef.ts");
        }
        other => panic!("expected StalePatch, got {other:?}"),
    }
}

// The web build's test of the react-native-web patch is in `tests/build.rs`, with the other web
// builds: in this binary, the web build beside the native one makes macOS's linker warn that
// `__eh_frame` is too large.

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
    let code = bundle_native_for_tests(&app, &options()).await.unwrap();
    assert!(code.contains("MARKER_MAP_VIEW"), "the map component is not in the bundle");
    // The field that the patch does not name proves that the build gives a `!:` field an instance property.
    assert!(code.contains("_defineProperty(this, \"notPatched\""), "the build does not define fields; the check proves nothing");
    for name in ["context", "getNativeComponent", "getMapManagerCommand", "getUIManagerCommand"] {
        assert!(!code.contains(&format!("_defineProperty(this, \"{name}\"")), "{name} is an instance field");
    }
    assert_eq!(std::fs::read(root.join("src/MapView.tsx")).unwrap(), source, "the patch wrote to node_modules");
}
