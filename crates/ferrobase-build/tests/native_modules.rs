//! The native modules of the packages (plan 4e, Task 10, rulings 13, 14 and 47): each client build checks that the app
//! lists and has installed each module that a package needs, and the native build writes the list into `native.json`.
use crate::native_app;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{DevOptions, DevWeb};
use ferrobase_build::{
    BuildError, BuildOptions, Bytecode, Cancel, ClientPackage, CompileWatch, DevNative, NativeOptions, Platform, build_native, build_web,
    read_native_manifest,
};
use native_app::{App, options};

const MODULE: &str = "native-probe-a";

fn write(root: &Path, relative: &str, text: &str) {
    let file = root.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A web app with a stand-in `one` package (as `build.rs` makes it) and one shell page, by its canonical path.
fn web_app() -> (tempfile::TempDir, PathBuf) {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "package.json", "{\"name\": \"tiny\"}");
    write(&root, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&root, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write(&root, "app/index.tsx", "export default function Page() { return 'MARKER_SHELL_HOME' }\n");
    (dir, root)
}

/// How the app holds a module: in `devDependencies` (and the other fields), and in `node_modules`.
#[derive(Clone, Copy)]
struct Hold {
    listed: bool,
    installed: bool,
}

const LISTED_AND_INSTALLED: Hold = Hold { listed: true, installed: true };

/// Makes `module` of `app` as `hold` says. The listing is in `devDependencies` only (ruling 13).
fn hold(app: &Path, module: &str, hold: Hold) {
    let file = app.join("package.json");
    let mut package: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    if hold.listed {
        package["devDependencies"][module] = serde_json::json!("1.0.0");
    }
    std::fs::write(&file, serde_json::to_string_pretty(&package).unwrap()).unwrap();
    if hold.installed {
        write(app, &format!("node_modules/{module}/package.json"), &format!("{{\"name\": \"{module}\", \"version\": \"1.0.0\"}}"));
    }
}

/// The package `name` of `app` that needs `modules`; it has no routes, so the code of a build does not depend on it.
fn package(app: &Path, name: &str, modules: &[&str]) -> ClientPackage {
    ClientPackage {
        name: name.into(),
        version: "1.0.0".into(),
        dir: app.join("packages").join(name),
        companion: None,
        companion_missing: None,
        routes: None,
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: modules.iter().map(ToString::to_string).collect(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: BTreeMap::new(),
        config_bools: Vec::new(),
    }
}

fn native_options(packages: Vec<ClientPackage>) -> NativeOptions {
    NativeOptions {
        platform: Platform::Ios,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: CompileWatch::default().with_client_packages(packages),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// The `native.json` text of a native build of `app` with `packages`, in a directory that the caller keeps.
async fn native_json(app: &Path, packages: Vec<ClientPackage>) -> Result<(tempfile::TempDir, String), BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    build_native(app, &dir, &native_options(packages)).await?;
    let text = std::fs::read_to_string(dir.join("native.json")).unwrap();
    Ok((out, text))
}

async fn web_result(app: &Path, packages: Vec<ClientPackage>) -> Result<(), BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let watch = CompileWatch::default().with_client_packages(packages);
    build_web(app, &out.path().join("web"), &BuildOptions { minify: false, watch, ..Default::default() }).await.map(|_| ())
}

fn assert_missing(error: &BuildError, package: &str, module: &str, reason: &str) {
    match error {
        BuildError::NativeModuleMissing { package: p, module: m, reason: r } => {
            assert_eq!((p.as_str(), m.as_str(), r.as_str()), (package, module, reason));
        }
        other => panic!("expected native_module_missing, got {other:#}"),
    }
    assert_eq!(error.code(), "native_module_missing");
}

/// N1.
#[tokio::test]
async fn a_listed_and_installed_module_passes() {
    let (_dir, web) = web_app();
    hold(&web, MODULE, LISTED_AND_INSTALLED);
    web_result(&web, vec![package(&web, "notes", &[MODULE])]).await.unwrap();

    let app = App::new();
    hold(&app.root, MODULE, LISTED_AND_INSTALLED);
    hold(&app.root, "native-probe-b", Hold { listed: true, installed: false });
    app.write("node_modules/native-probe-b/package.json", "{\"name\": \"native-probe-b\", \"version\": \"1.0.0\"}");
    // Two packages, a repeated module and an unsorted list: the manifest has the sorted union.
    let packages = vec![package(&app.root, "notes", &["native-probe-b", MODULE]), package(&app.root, "other", &[MODULE])];
    let (out, text) = native_json(&app.root, packages).await.unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["nativeModules"], serde_json::json!([MODULE, "native-probe-b"]), "{text}");
    let manifest = read_native_manifest(&out.path().join("native")).unwrap();
    assert_eq!(manifest.native_modules, [MODULE, "native-probe-b"]);
}

/// The twin of N1 for a workspace (final pass of Task 10): a module that a hoisted install puts in the `node_modules` of
/// a directory above the app, and a module that is a link (as pnpm makes it), are installed. Both builds pass; with the
/// hoisted module gone, the web build stops with `not_installed`.
#[tokio::test]
async fn a_hoisted_or_linked_module_is_installed() {
    let workspace = ferrobase_testlog::private_tempdir();
    let root = workspace.path().canonicalize().unwrap();
    let store = root.join("store/native-probe-b");
    write(&store, "package.json", "{\"name\": \"native-probe-b\", \"version\": \"1.0.0\"}");
    write(&root, &format!("node_modules/{MODULE}/package.json"), &format!("{{\"name\": \"{MODULE}\", \"version\": \"1.0.0\"}}"));
    let both = [MODULE, "native-probe-b"];
    let link_b = |app: &Path| {
        hold(app, "native-probe-b", Hold { listed: true, installed: false });
        std::fs::create_dir_all(app.join("node_modules")).unwrap();
        std::os::unix::fs::symlink(&store, app.join("node_modules/native-probe-b")).unwrap();
    };

    // The web app is a directory of the workspace: the module `native-probe-a` is hoisted to the workspace root.
    let web = root.join("web");
    write(&web, "package.json", "{\"name\": \"tiny\"}");
    write(&web, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&web, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write(&web, "app/index.tsx", "export default function Page() { return 'MARKER_SHELL_HOME' }\n");
    hold(&web, MODULE, Hold { listed: true, installed: false });
    link_b(&web);
    web_result(&web, vec![package(&web, "notes", &both)]).await.unwrap();

    // The native fixture is in a temporary directory of its own (its parent is shared, so nothing is hoisted there):
    // the linked module.
    let app = App::new();
    link_b(&app.root);
    let (_out, text) = native_json(&app.root, vec![package(&app.root, "notes", &["native-probe-b"])]).await.unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["nativeModules"], serde_json::json!(["native-probe-b"]), "{text}");

    std::fs::remove_dir_all(root.join("node_modules")).unwrap();
    let error = web_result(&web, vec![package(&web, "notes", &both)]).await.unwrap_err();
    assert_missing(&error, "notes", MODULE, "not_installed");
}

/// N2: each build refuses a module that is not listed or not installed. Twin: N1.
#[tokio::test]
async fn a_missing_module_stops_each_build() {
    let not_listed = Hold { listed: false, installed: true };
    let not_installed = Hold { listed: true, installed: false };
    for (state, reason) in [(not_listed, "not_listed"), (not_installed, "not_installed")] {
        let (_dir, web) = web_app();
        hold(&web, MODULE, state);
        let error = web_result(&web, vec![package(&web, "notes", &[MODULE])]).await.unwrap_err();
        assert_missing(&error, "notes", MODULE, reason);

        let app = App::new();
        hold(&app.root, MODULE, state);
        let Err(error) = native_json(&app.root, vec![package(&app.root, "notes", &[MODULE])]).await else {
            panic!("the native build passed with a module that is {reason}");
        };
        assert_missing(&error, "notes", MODULE, reason);
    }
}

/// The message names the package, the module and the fix.
#[tokio::test]
async fn the_message_names_the_package_and_the_module() {
    let (_dir, web) = web_app();
    let error = web_result(&web, vec![package(&web, "notes", &["react-native-keychain"])]).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "native_module_missing: the package notes needs the native module react-native-keychain, which the app's package.json does not list \
         in dependencies, peerDependencies or devDependencies; add it and build the store binary again"
    );
}

/// The first error is the first in (package, module) order, whatever the order of the list.
#[tokio::test]
async fn the_first_missing_module_is_in_package_and_module_order() {
    let (_dir, web) = web_app();
    let packages = vec![package(&web, "zeta", &["native-probe-a"]), package(&web, "alpha", &["native-probe-z", "native-probe-m"])];
    let error = web_result(&web, packages).await.unwrap_err();
    assert_missing(&error, "alpha", "native-probe-m", "not_listed");
}

/// N3.
#[tokio::test]
async fn no_module_no_field() {
    let app = App::new();
    assert!(!app.read("package.json").contains("native-probe"));
    let (_out, text) = native_json(&app.root, vec![package(&app.root, "notes", &[])]).await.unwrap();
    assert!(!text.contains("nativeModules"), "{text}");
    let (_out, text) = native_json(&app.root, Vec::new()).await.unwrap();
    assert!(!text.contains("nativeModules"), "{text}");
}

/// The bundle id of a native build of `app` with `packages`.
async fn bundle_id(app: &Path, packages: Vec<ClientPackage>) -> String {
    let (_out, text) = native_json(app, packages).await.unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["bundleId"].as_str().unwrap().to_string()
}

/// N4: same code, same `package.json` (the module is listed and installed in each); only the manifests differ.
#[tokio::test]
async fn the_modules_change_the_bundle_id() {
    let app = App::new();
    hold(&app.root, "a", LISTED_AND_INSTALLED);
    let with = || vec![package(&app.root, "notes", &["a"])];
    let without = || vec![package(&app.root, "notes", &[])];
    let first = bundle_id(&app.root, with()).await;
    assert_eq!(first, bundle_id(&app.root, with()).await);
    let plain = bundle_id(&app.root, without()).await;
    assert_ne!(first, plain);
    // The names are the input, not only that there are some.
    hold(&app.root, "b", LISTED_AND_INSTALLED);
    assert_ne!(first, bundle_id(&app.root, vec![package(&app.root, "notes", &["b"])]).await);
    assert_ne!(first, bundle_id(&app.root, vec![package(&app.root, "notes", &["a", "b"])]).await);
}

/// N5, web: the dev engine stops at its start and at no later build with a module that is not listed. Twin: listed.
#[tokio::test]
async fn the_dev_web_engine_checks_the_modules() {
    let (_dir, app) = web_app();
    let watch = CompileWatch::default().with_client_packages(vec![package(&app, "notes", &[MODULE])]);
    let Err(error) = DevWeb::start(&app, DevOptions { watch: watch.clone(), ..DevOptions::default() }).await else {
        panic!("the dev engine started with a module that is not listed");
    };
    assert_missing(&error, "notes", MODULE, "not_listed");

    hold(&app, MODULE, LISTED_AND_INSTALLED);
    let (dev, first) = DevWeb::start(&app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    dev.close().await.unwrap();
}

/// N5, web, the full build of a running engine: a package that is added with a module that is not listed.
#[tokio::test]
async fn the_dev_web_full_build_checks_the_modules() {
    let (_dir, app) = web_app();
    let watch = CompileWatch::default();
    let (dev, first) = DevWeb::start(&app, DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    watch.set_client_packages(vec![package(&app, "notes", &[MODULE])]);
    let Err(error) = dev.full_build().await else { panic!("the full build passed with a module that is not listed") };
    assert_missing(&error, "notes", MODULE, "not_listed");
    hold(&app, MODULE, LISTED_AND_INSTALLED);
    dev.full_build().await.unwrap();
    dev.close().await.unwrap();
}

/// N5, native: the same for `DevNative`, at its start and at a full build.
#[tokio::test]
async fn the_dev_native_engine_checks_the_modules() {
    let app = App::new();
    let watch = CompileWatch::default().with_client_packages(vec![package(&app.root, "notes", &[MODULE])]);
    let Err(error) =
        DevNative::start(&app.root, ferrobase_build::NativeDevOptions { watch: watch.clone(), ..options(Platform::Ios) }).await
    else {
        panic!("the dev engine started with a module that is not listed");
    };
    assert_missing(&error, "notes", MODULE, "not_listed");

    // A running engine whose package set gains a module that the app does not list.
    let running = CompileWatch::default();
    let (dev, first) =
        DevNative::start(&app.root, ferrobase_build::NativeDevOptions { watch: running.clone(), ..options(Platform::Ios) }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    running.set_client_packages(vec![package(&app.root, "notes", &[MODULE])]);
    let Err(error) = dev.full_build().await else { panic!("the full build passed with a module that is not listed") };
    assert_missing(&error, "notes", MODULE, "not_listed");
    hold(&app.root, MODULE, LISTED_AND_INSTALLED);
    dev.full_build().await.unwrap();
    dev.close().await.unwrap();

    // Twin: listed and installed, the engine starts.
    let (dev, first) = DevNative::start(&app.root, ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    dev.close().await.unwrap();
}

/// Makes `node_modules/@ferrobase` of `app` a directory with a link to each of `packages` of the repository (as
/// pnpm's `link:` makes it), in place of the link to the fixture's scope directory.
fn ferrobase_scope(app: &Path, packages: &[&str]) {
    let scope = app.join("node_modules/@ferrobase");
    std::fs::remove_file(&scope).unwrap();
    std::fs::create_dir(&scope).unwrap();
    for name in packages {
        std::os::unix::fs::symlink(native_app::repo().join(name), scope.join(name)).unwrap();
    }
}

/// A route that imports `@ferrobase/client/files`.
const FILES_PROBE: &str =
    "import { saveFile } from '@ferrobase/client/files'\nexport default function Probe() { return String(saveFile) }\n";

/// Ruling N2 of the native-modules plan: on native, `@ferrobase/client/files` imports `@ferrobase/native`. An app with
/// no `@ferrobase/native` gets an error that names the package to add.
#[tokio::test]
async fn client_files_without_ferrobase_native_names_the_package_to_add() {
    let app = App::new();
    ferrobase_scope(&app.root, &["client"]);
    app.write("app/files-probe.tsx", FILES_PROBE);
    let Err(error) = native_json(&app.root, Vec::new()).await else { panic!("the build passed with no @ferrobase/native") };
    let text = format!("{error:#}");
    assert!(text.contains("@ferrobase/native"), "{text}");
    assert!(text.contains("add `@ferrobase/native` to the app's dependencies and build the binary again"), "{text}");

    // Twin: with @ferrobase/native linked, the build passes.
    let app = App::new();
    ferrobase_scope(&app.root, &["client", "native"]);
    app.write("app/files-probe.tsx", FILES_PROBE);
    native_json(&app.root, Vec::new()).await.unwrap_or_else(|error| panic!("{error:#}"));
}
