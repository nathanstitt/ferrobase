//! The client parts of a Rust package (plan 4e, Task 11, rulings 3, 38, 39 and 60): the test package `fbclient` has its
//! routes, a settings screen and a help topic in the companion npm package `@ferrobase/fbclient-client`
//! (`tests/fixtures/fbclient-client`). Each test puts the companion in a pnpm store (`node_modules/.pnpm/…`) with a link
//! to it, in the `node_modules` of its app or of a directory above the app (a hoisted workspace).
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. A command is waited on by its exit.
use crate::common;

use std::{
    io::Read as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

// The binary `ferrobase` of a test run has the feature `pkg-fbtest`, so it holds `fbclient`.
use common::{EXAMPLE, PUBLIC_URL, copy_dir, exit_output, ferrobase, ferrobase_test, start_command};
use ferrobase::app::App;
use ferrobase_build::{
    BuildError, BuildOptions, Bytecode, Cancel, ClientPackage, CompileWatch, DevNative, NativeDevOptions, NativeOptions, Platform,
    dev::{DevOptions, DevWeb},
};
use serde_json::{Value, json};

const COMPANION: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fbclient-client");
const NPM: &str = "@ferrobase/fbclient-client";
/// The place of the companion in a pnpm store, below a `node_modules`.
const STORE: &str = ".pnpm/@ferrobase+fbclient-client@1.0.0/node_modules/@ferrobase/fbclient-client";

/// Where the app has the companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// No companion.
    Missing,
    /// `<app>/node_modules/@ferrobase/fbclient-client`, a link into `<app>/node_modules/.pnpm`.
    InApp,
    /// `<root>/node_modules/@ferrobase/fbclient-client`, a link into `<root>/node_modules/.pnpm`, and the app is
    /// `<root>/app`: the workspace of pnpm's `nodeLinker: hoisted`.
    Hoisted,
}

const LAYOUTS: [Layout; 2] = [Layout::InApp, Layout::Hoisted];

/// An app that installs `fbclient`.
struct ClientApp {
    root: tempfile::TempDir,
    /// The app directory.
    app: PathBuf,
    /// The real directory of the companion in its store.
    companion: PathBuf,
    /// The `node_modules` that has the link to the companion.
    modules: PathBuf,
}

impl ClientApp {
    fn path(&self) -> &Path {
        &self.app
    }

    /// The route file of the companion as the build names it, relative to the app.
    fn route_label(&self) -> String {
        let up = if self.app == self.root.path() { "" } else { "../" };
        format!("{up}node_modules/{NPM}/routes/index.tsx")
    }
}

/// `node_modules` of links to the example's: the scope `@ferrobase` and the store `.pnpm` are directories of their own,
/// so that a test can add the companion with no write into the example.
fn link_modules(modules: &Path) {
    let example_modules = Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap();
    std::fs::create_dir_all(modules).unwrap();
    for entry in std::fs::read_dir(&example_modules).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "@ferrobase" || entry.file_name() == ".pnpm" {
            std::fs::create_dir_all(modules.join(entry.file_name())).unwrap();
            for inner in std::fs::read_dir(entry.path()).unwrap() {
                let inner = inner.unwrap();
                std::os::unix::fs::symlink(inner.path(), modules.join(entry.file_name()).join(inner.file_name())).unwrap();
            }
        } else {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
}

/// A copy of the example that installs `fbclient` (`ferrobase.packages`), in a directory of mode 0700, with the companion
/// as `layout` says.
fn client_app(layout: Layout) -> ClientApp {
    let root = ferrobase_testlog::private_tempdir();
    let app = if layout == Layout::Hoisted { root.path().join("app") } else { root.path().to_path_buf() };
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.join(&name));
        } else {
            std::fs::create_dir_all(&app).unwrap();
            std::fs::copy(entry.path(), app.join(&name)).unwrap();
        }
    }
    link_modules(&app.join("node_modules"));
    let modules = if layout == Layout::Hoisted { root.path().join("node_modules") } else { app.join("node_modules") };
    let companion = modules.join(STORE);
    if layout != Layout::Missing {
        copy_dir(Path::new(COMPANION), &companion);
        std::fs::create_dir_all(modules.join("@ferrobase")).unwrap();
        std::os::unix::fs::symlink(Path::new("..").join(STORE), modules.join(NPM)).unwrap();
    }
    // A shell page that reads `ferrobase:packages`, as a navigation bar does, so that the module is in the bundle.
    write(
        &app,
        "app/packages.tsx",
        "import { packages } from 'ferrobase:packages'\nexport default function Packages() { return JSON.stringify(packages) }\n",
    );
    let file = app.join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbclient"]);
    std::fs::write(file, package.to_string()).unwrap();
    ClientApp { root, app, companion, modules }
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// `ferrobase build --app <app> --out <out> --json`, and its one JSON object.
fn web_build(app: &Path, out: &Path) -> (Output, Value) {
    let output = exit_output(&mut ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.to_str().unwrap(), "--json"]));
    let text = stdout(&output);
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {text:?}\nstderr: {}", stderr(&output)));
    (output, value)
}

/// `ferrobase build-native --platform ios --plain-js` of `app` into `out`.
fn native_build(app: &Path, out: &Path) -> Output {
    exit_output(&mut ferrobase(&[
        "build-native",
        "--app",
        app.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--platform",
        "ios",
        "--plain-js",
        "--json",
    ]))
}

/// The text of each file below `dir`.
fn texts(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                found.push((path, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    found
}

fn is_script(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "js")
}

fn assert_no_file_has(dir: &Path, marker: &str) {
    for (path, text) in texts(dir) {
        assert!(!text.contains(marker), "{} has {marker}", path.display());
    }
}

/// No text has a path of this machine (the app or the directory above it, as given or canonical) or a place in a store.
fn assert_no_machine_path(client: &ClientApp, what: &str, text: &str) {
    for root in [client.root.path().to_path_buf(), client.root.path().canonicalize().unwrap()] {
        assert!(!text.contains(root.to_str().unwrap()), "{what} has a path of this machine");
    }
    assert!(!text.contains(".pnpm"), "{what} has a store path");
}

async fn client_packages(app: &Path) -> Vec<ClientPackage> {
    App::load(app, &ferrobase::core_package::ManagerRoles::NONE, ferrobase::rust_packages::compiled_in().unwrap())
        .await
        .unwrap()
        .client_packages()
}

/// The watch of a dev engine of `app`, as the binary gives it: the client packages and the map of the imports between
/// packages (the example's `drive` imports an entry of `notes`).
async fn watch_of(app: &Path) -> CompileWatch {
    let rust = ferrobase::rust_packages::compiled_in().unwrap();
    let loaded = App::load(app, &ferrobase::core_package::ManagerRoles::NONE, rust).await.unwrap();
    CompileWatch::default().with_client_packages(loaded.client_packages()).with_package_imports(loaded.package_imports())
}

fn fbclient(packages: &[ClientPackage]) -> &ClientPackage {
    packages.iter().find(|package| package.name == "fbclient").expect("fbclient is a client package")
}

/// RC1: the routes of the companion mount at `/fbclient/`, and `ferrobase:packages` lists the package, on the web and on
/// native, with the companion in the app's `node_modules` and in the `node_modules` of the directory above (hoisted). The
/// package is inactive (its required secret `token` has no value): it mounts all the same (ruling 60).
#[tokio::test]
async fn a_rust_package_mounts_its_routes() {
    assert_eq!(ferrobase_pkg_fbtest::CLIENT_PROBE_DECL.required, ["token"], "the package must be inactive with no settings");
    for layout in LAYOUTS {
        let client = client_app(layout);
        let packages = client_packages(client.path()).await;
        let package = fbclient(&packages);
        // The link path where Node's lookup finds the companion, never the place in the store.
        assert_eq!(package.dir, client.modules.join(NPM), "{layout:?}");
        assert_eq!(package.companion.as_deref(), Some(NPM), "{layout:?}");
        assert_eq!(package.companion_missing, None, "{layout:?}");
        assert_eq!(package.schema, None);
        assert_eq!(package.required_peers, ["fbtest"]);
        assert_eq!(package.routes.as_deref(), Some("routes"));
        assert_eq!(package.help_tokens.get("fbclient-greeting").map(String::as_str), Some("pkg.fbclient.greeting"));
        // A Rust package with no client part (the peer fbtest) has no entry, and a JS package is no companion.
        assert!(packages.iter().all(|package| package.name != "fbtest"), "{packages:?}");
        assert!(packages.iter().filter(|package| package.name != "fbclient").all(|package| package.companion.is_none()));

        let out = ferrobase_testlog::private_tempdir();
        let web = out.path().join("web");
        let (output, result) = web_build(client.path(), &web);
        assert_eq!(output.status.code(), Some(0), "{layout:?}: {result}\nstderr: {}", stderr(&output));
        let manifest: Value = serde_json::from_slice(&std::fs::read(web.join("build.json")).unwrap()).unwrap();
        let chunk = manifest["routes"]["/fbclient/index"].as_str().unwrap_or_else(|| panic!("no route /fbclient/index: {manifest}"));
        assert!(std::fs::read_to_string(web.join(chunk)).unwrap().contains("MARKER_FBCLIENT_INDEX"), "{chunk}");
        let files = texts(&web);
        assert!(!files.is_empty());
        // The minifier may quote a text with any quote character.
        let listed: Vec<_> = files.iter().filter(|(path, text)| is_script(path) && text.contains("fbclient:about")).collect();
        assert!(!listed.is_empty(), "no chunk lists the help topic fbclient:about");
        assert!(listed.iter().any(|(_, text)| text.contains("label:`Test`")), "the chunk of ferrobase:packages has no nav label");
        assert!(files.iter().any(|(_, text)| text.contains("{{fbclient-greeting}}")), "no chunk has the help text of the companion");
        for (path, text) in &files {
            assert_no_machine_path(&client, &path.display().to_string(), text);
        }
        assert_no_machine_path(&client, "the JSON result", &result.to_string());

        let native = out.path().join("native");
        let output = native_build(client.path(), &native);
        assert_eq!(output.status.code(), Some(0), "{layout:?}: {}\nstderr: {}", stdout(&output), stderr(&output));
        let bundle = std::fs::read_to_string(native.join("bundle.js")).unwrap();
        assert!(bundle.contains("\"/app/fbclient/index.tsx\""), "the native bundle has no key of the route");
        assert!(bundle.contains("MARKER_FBCLIENT_INDEX"), "the native bundle has no route text");
        assert!(bundle.contains("fbclient:about"), "the native bundle does not list the help topic");
        assert_no_machine_path(&client, "the native bundle", &bundle);
    }
}

/// React Compiler reads the files of a companion as app code (ruling 7): a hook that is called on a condition in its route
/// is a function that the compiler skips, and the report names the file by its link path, relative to the app.
#[tokio::test]
async fn the_compiler_reads_the_companion() {
    for layout in LAYOUTS {
        let client = client_app(layout);
        write(
            &client.companion,
            "routes/index.tsx",
            "import { useState } from 'react'\nexport default function FbclientIndex({ on }: { on: boolean }) {\n    if (on) {\n        useState(0)\n    }\n    return 'MARKER_FBCLIENT_INDEX'\n}\n",
        );
        let out = ferrobase_testlog::private_tempdir();
        let (output, result) = web_build(client.path(), &out.path().join("web"));
        assert_eq!(output.status.code(), Some(0), "{layout:?}: {result}\nstderr: {}", stderr(&output));
        let report = &result["reactCompiler"];
        assert_eq!(report["state"], "on", "{report}");
        let skipped = report["skipped"].as_array().unwrap_or_else(|| panic!("no skipped list: {report}"));
        let file = client.route_label();
        assert!(skipped.iter().any(|entry| entry["file"] == file.as_str()), "{layout:?}: the compiler did not read {file}: {report}");
    }
}

/// RC1 in dev, web and native, with the companion in the app and hoisted: the route table names the route file of the
/// companion by its link path (no store path, not absolute), the page's lazy compile of it has its text, and the native
/// dev bundle has the mount and the text.
#[tokio::test]
async fn the_dev_engines_mount_the_companion() {
    for layout in LAYOUTS {
        let client = client_app(layout);
        let watch = watch_of(client.path()).await;
        let (dev, first) = DevWeb::start(client.path(), DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
        first.build.unwrap_or_else(|errors| panic!("{layout:?}: {errors:#?}"));
        let ids = dev.lazy_ids();
        assert!(!ids.is_empty());
        // A page names a file of the app by its path, and a file above the app by a token (as any file outside it).
        let id = match layout {
            Layout::Hoisted => ids.iter().find(|id| id.starts_with("@ext/")),
            _ => ids.iter().find(|id| id.starts_with(&client.route_label())),
        };
        let id = id.unwrap_or_else(|| panic!("{layout:?}: no lazy id of the route of the companion: {ids:?}"));
        assert!(ids.iter().all(|id| !id.contains(".pnpm") && !id.contains("..") && !Path::new(id).is_absolute()), "{ids:?}");
        dev.register_client("c1").await;
        let lazy = dev.lazy(id, "c1").await.unwrap_or_else(|error| panic!("{layout:?}: the lazy compile failed: {error:#?}"));
        assert!(lazy.code.contains("MARKER_FBCLIENT_INDEX"), "{}", lazy.code);
        dev.close().await.unwrap();

        let (dev, first) = DevNative::start(client.path(), native_dev_options(watch)).await.unwrap();
        let chunk = &first.build.as_ref().unwrap_or_else(|errors| panic!("{layout:?}: {errors:#?}")).chunk;
        assert!(chunk.contains("\"/app/fbclient/index.tsx\""), "{layout:?}: the native dev entry has no mount");
        let text = dev.bundle().await.unwrap().build_text.clone();
        assert!(text.contains("MARKER_FBCLIENT_INDEX"), "{layout:?}: the route text is not in the native dev bundle");
        // Final pass (Task 11): the native dev entry and bundle have no absolute path of this machine. (The dev engines
        // name each module by Rolldown's id of it, relative to the app, in web and in native dev alike: a store path
        // there is relative, and that naming is the dev runtime's, not this package's.)
        let texts: [(&str, &str); 2] = [("the native dev entry", chunk), ("the native dev bundle", &text)];
        for (what, text) in texts {
            for root in [client.root.path().to_path_buf(), client.root.path().canonicalize().unwrap()] {
                assert!(!text.contains(root.to_str().unwrap()), "{layout:?}: {what} has a path of this machine");
            }
        }
        dev.close().await.unwrap();
    }
}

fn assert_client_missing(error: &BuildError) {
    match error {
        BuildError::RustClientMissing { package, npm } => assert_eq!((package.as_str(), npm.as_str()), ("fbclient", NPM)),
        other => panic!("expected rust_client_missing, got {other:#}"),
    }
    assert_eq!(error.code(), "rust_client_missing");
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

fn native_dev_options(watch: CompileWatch) -> NativeDevOptions {
    NativeDevOptions {
        platform: Platform::Ios,
        env: ferrobase_build::BuildEnv::new(),
        fast_refresh: false,
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        maps: false,
        watch,
        engine: 1,
    }
}

/// The first error of each client build of `app` with `packages`: web, native, dev web and dev native.
async fn errors_of_each_build(app: &Path, packages: Vec<ClientPackage>) -> Vec<BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let watch = CompileWatch::default().with_client_packages(packages.clone());
    let web = ferrobase_build::build_web(
        app,
        &out.path().join("web"),
        &BuildOptions { minify: false, watch: watch.clone(), ..Default::default() },
    )
    .await
    .expect_err("the web build passed");
    let native = ferrobase_build::build_native(app, &out.path().join("native"), &native_options(packages)).await.expect_err("native");
    let Err(dev_web) = DevWeb::start(app, DevOptions { watch: watch.clone(), ..DevOptions::default() }).await else {
        panic!("the dev web engine started");
    };
    let Err(dev_native) = DevNative::start(app, native_dev_options(watch)).await else { panic!("the dev native engine started") };
    vec![web, native, dev_web, dev_native]
}

/// RC2: with no companion, each client build stops with `rust_client_missing` (web, native, dev web and dev native),
/// before the scan and before the native check (Task 10). The twin is RC1.
#[tokio::test]
async fn a_missing_companion_stops_the_build() {
    let client = client_app(Layout::Missing);
    let packages = client_packages(client.path()).await;
    let package = fbclient(&packages);
    assert_eq!(package.companion_missing.as_deref(), Some(NPM));
    assert_eq!(package.companion.as_deref(), Some(NPM));
    assert_eq!(package.dir, client.path().join("node_modules").join(NPM), "a path where the app would have it, not an empty dir");

    // The command: its JSON error has the code and names the package and the companion.
    let out = ferrobase_testlog::private_tempdir();
    let (output, result) = web_build(client.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "rust_client_missing", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains(NPM), "{message}");
    let output = native_build(client.path(), &out.path().join("native"));
    assert_ne!(output.status.code(), Some(0));
    assert!(stdout(&output).contains("rust_client_missing"), "{}\nstderr: {}", stdout(&output), stderr(&output));

    // A native module that the app does not list comes after the companion (ruling 39).
    let mut with_module = packages.clone();
    for package in &mut with_module {
        package.native_modules = vec!["native-probe-unlisted".to_string()];
    }
    for error in errors_of_each_build(client.path(), with_module).await {
        assert_client_missing(&error);
    }
    assert_no_file_has(out.path(), "MARKER_FBCLIENT");
}

/// RC2, a running dev engine: a full build after the companion went away stops the same way.
#[tokio::test]
async fn a_full_build_checks_the_companion() {
    let client = client_app(Layout::InApp);
    let packages = client_packages(client.path()).await;
    let gone: Vec<_> = packages
        .iter()
        .cloned()
        .map(|mut package| {
            if package.name == "fbclient" {
                package.companion_missing = Some(NPM.to_string());
            }
            package
        })
        .collect();

    let watch = watch_of(client.path()).await;
    let (dev, first) = DevWeb::start(client.path(), DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    watch.set_client_packages(gone.clone());
    let Err(error) = dev.full_build().await else { panic!("the web full build passed with no companion") };
    assert_client_missing(&error);
    dev.close().await.unwrap();

    let watch = watch_of(client.path()).await;
    let (dev, first) = DevNative::start(client.path(), native_dev_options(watch.clone())).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    watch.set_client_packages(gone);
    let Err(error) = dev.full_build().await else { panic!("the native full build passed with no companion") };
    assert_client_missing(&error);
    dev.close().await.unwrap();
}

/// A companion that the lookup cannot read is no missing companion: each build stops with the read error, which names
/// the file relative to the app. The load of the app logs it and lists the package.
#[tokio::test]
async fn an_unreadable_companion_is_a_read_error() {
    let client = client_app(Layout::InApp);
    let store_dir = client.modules.join(".pnpm/@ferrobase+fbclient-client@1.0.0");
    std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let packages = client_packages(client.path()).await;
    let errors = errors_of_each_build(client.path(), packages.clone()).await;
    std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let package = fbclient(&packages);
    assert_eq!((package.companion.as_deref(), package.companion_missing.as_deref()), (Some(NPM), None));
    for error in errors {
        match &error {
            BuildError::Io { action: "read", path, .. } => {
                assert_eq!(path, Path::new("node_modules/@ferrobase/fbclient-client/package.json"), "{error}");
            }
            other => panic!("expected a read error, got {other:#}"),
        }
    }
}

/// RC2, the decl paths: a companion with no `routes` directory (or a `routes` that is a file) is `rust_client_path`
/// naming the package and the field, on the web and on native.
#[tokio::test]
async fn a_companion_without_its_routes_is_refused() {
    let client = client_app(Layout::InApp);
    std::fs::remove_dir_all(client.companion.join("routes")).unwrap();
    let out = ferrobase_testlog::private_tempdir();
    let (output, result) = web_build(client.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "rust_client_path", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains("routes"), "{message}");

    write(&client.companion, "routes", "not a directory\n");
    let packages = client_packages(client.path()).await;
    let error =
        ferrobase_build::build_native(client.path(), &out.path().join("native"), &native_options(packages.clone())).await.unwrap_err();
    match &error {
        BuildError::RustClientPath { package, field } => assert_eq!((package.as_str(), *field), ("fbclient", "routes")),
        other => panic!("expected rust_client_path, got {other:#}"),
    }
    // A `help` that leaves the companion through a link is refused the same way.
    std::fs::remove_file(client.companion.join("routes")).unwrap();
    copy_dir(&Path::new(COMPANION).join("routes"), &client.companion.join("routes"));
    let outside = ferrobase_testlog::private_tempdir();
    copy_dir(&Path::new(COMPANION).join("help"), &outside.path().join("help"));
    std::fs::remove_dir_all(client.companion.join("help")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("help"), client.companion.join("help")).unwrap();
    let error = ferrobase_build::build_native(client.path(), &out.path().join("native"), &native_options(packages)).await.unwrap_err();
    match &error {
        BuildError::RustClientPath { package, field } => assert_eq!((package.as_str(), *field), ("fbclient", "help")),
        other => panic!("expected rust_client_path, got {other:#}"),
    }
}

fn assert_client_dir(error: &BuildError, other: &str) {
    match error {
        BuildError::RustClientDir { package, other: found } => assert_eq!((package.as_str(), found.as_str()), ("fbclient", other)),
        error => panic!("expected rust_client_dir, got {error:#}"),
    }
    assert_eq!(error.code(), "rust_client_dir");
}

/// The directories that the decl of `fbclient` names, in `dir`: so that only the check of the companion's own directory
/// can refuse it.
fn give_client_dirs(dir: &Path) {
    for part in ["routes", "settings", "help"] {
        copy_dir(&Path::new(COMPANION).join(part), &dir.join(part));
    }
}

/// The companion's own directory: a companion that is the app, a directory that holds the app, or the directory of
/// another package is refused on each build, so that it owns no file of the shell or of that package. The twin is RC1.
#[tokio::test]
async fn a_companion_that_is_another_directory_is_refused() {
    // The link of the companion leads to the app itself.
    let client = client_app(Layout::InApp);
    give_client_dirs(client.path());
    std::fs::remove_file(client.modules.join(NPM)).unwrap();
    std::os::unix::fs::symlink(client.path(), client.modules.join(NPM)).unwrap();
    let packages = client_packages(client.path()).await;
    assert_eq!(fbclient(&packages).companion_missing, None, "the app's package.json makes the lookup find it");
    for error in errors_of_each_build(client.path(), packages).await {
        assert_client_dir(&error, "the app");
    }

    // The hoisted link leads to the directory above the app (the workspace root).
    let client = client_app(Layout::Hoisted);
    write(client.root.path(), "package.json", "{\"name\": \"workspace\", \"private\": true}\n");
    give_client_dirs(client.root.path());
    std::fs::remove_file(client.modules.join(NPM)).unwrap();
    std::os::unix::fs::symlink(client.root.path(), client.modules.join(NPM)).unwrap();
    let packages = client_packages(client.path()).await;
    for error in errors_of_each_build(client.path(), packages).await {
        assert_client_dir(&error, "the app");
    }

    // The link leads to the directory of the JS package `notes`.
    let client = client_app(Layout::InApp);
    write(client.path(), "packages/notes/package.json", "{\"name\": \"notes\", \"private\": true}\n");
    give_client_dirs(&client.path().join("packages/notes"));
    std::fs::remove_file(client.modules.join(NPM)).unwrap();
    std::os::unix::fs::symlink(client.path().join("packages/notes"), client.modules.join(NPM)).unwrap();
    let packages = client_packages(client.path()).await;
    for error in errors_of_each_build(client.path(), packages).await {
        assert_client_dir(&error, "notes");
    }
}

/// A settings component that the companion does not have names the companion's `package.json` (relative to the app):
/// the decl is in the binary, and `packages/fbclient/manifest.ts` does not exist.
#[tokio::test]
async fn a_missing_settings_component_names_the_companion() {
    for layout in LAYOUTS {
        let client = client_app(layout);
        std::fs::remove_file(client.companion.join("settings/main.tsx")).unwrap();
        let out = ferrobase_testlog::private_tempdir();
        let (output, result) = web_build(client.path(), &out.path().join("web"));
        assert_ne!(output.status.code(), Some(0));
        assert_eq!(result["error"]["code"], "settings_component_missing", "{result}");
        let file = client.route_label().replace("routes/index.tsx", "package.json");
        assert_eq!(result["error"]["file"], file.as_str(), "{layout:?}: {result}");
    }
}

/// The help reader names a refused topic file relative to the app, also when the app's path is not canonical (`/var`
/// and `/private/var` on macOS): no `../../var/…` in the error. For a JS package and for a hoisted companion.
#[tokio::test]
async fn a_help_error_names_the_file_relative_to_the_app() {
    let topic = "---\ntitle: Bad\nsummary: An id with a capital\n---\nText\n";
    let client = client_app(Layout::Hoisted);
    write(client.path(), "packages/notes/help/Bad.md", topic);
    let out = ferrobase_testlog::private_tempdir();
    let (output, result) = web_build(client.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "help_topic_invalid", "{result}");
    assert_eq!(result["error"]["file"], "packages/notes/help/Bad.md", "{result}");
    assert_no_machine_path(&client, "the error", &result.to_string());

    std::fs::remove_file(client.path().join("packages/notes/help/Bad.md")).unwrap();
    write(&client.companion, "help/Bad.md", topic);
    let (output, result) = web_build(client.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["file"], "../node_modules/@ferrobase/fbclient-client/help/Bad.md", "{result}");
    assert_no_machine_path(&client, "the error", &result.to_string());
}

/// RC3: a shell route at the mount of the Rust package is `route_conflict_package`. The twin is RC1.
#[tokio::test]
async fn a_shell_route_at_the_rust_mount_is_refused() {
    let client = client_app(Layout::InApp);
    write(client.path(), "app/fbclient.tsx", "export default function Shell() { return 'MARKER_SHELL_FBCLIENT' }\n");
    let out = ferrobase_testlog::private_tempdir();
    let (output, result) = web_build(client.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "route_conflict_package", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains("app/fbclient.tsx"), "{message}");
}

/// The server-code guard holds for a companion: its route that imports `ferrobase:server` is refused. A `server/` file of
/// the companion is a plain client file (the guard knows only the server entries of JS packages), so the twin builds.
#[tokio::test]
async fn a_companion_cannot_import_server_code() {
    let client = client_app(Layout::InApp);
    write(&client.companion, "server/greeting.ts", "export const greeting = 'MARKER_COMPANION_SERVER_DIR'\n");
    write(
        &client.companion,
        "routes/index.tsx",
        "import { greeting } from '../server/greeting'\nexport default function FbclientIndex() { return greeting }\n",
    );
    let out = ferrobase_testlog::private_tempdir();
    let web = out.path().join("web");
    let (output, result) = web_build(client.path(), &web);
    assert_eq!(output.status.code(), Some(0), "{result}\nstderr: {}", stderr(&output));
    assert!(texts(&web).iter().any(|(_, text)| text.contains("MARKER_COMPANION_SERVER_DIR")));
    // Fix round 1 of Task 10b: the same on native, where the guard reads the same set.
    let native = out.path().join("native");
    let output = native_build(client.path(), &native);
    assert_eq!(output.status.code(), Some(0), "stdout: {}\nstderr: {}", stdout(&output), stderr(&output));
    let bundle = std::fs::read_to_string(native.join("bundle.js")).unwrap();
    assert!(bundle.contains("MARKER_COMPANION_SERVER_DIR"), "the native bundle has no companion server/ file");

    write(
        &client.companion,
        "routes/index.tsx",
        "import { db } from 'ferrobase:server'\nexport default function FbclientIndex() { return String(db) + 'MARKER_FBCLIENT_SERVER' }\n",
    );
    let (output, result) = web_build(client.path(), &web);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "server_code_imported", "{result}");
    assert_no_file_has(&web, "MARKER_FBCLIENT_SERVER");
}

/// `notes` mounts `pages/`, so that its `routes/index.tsx` reaches a bundle only through a refused import.
fn mount_notes_pages(app: &Path) {
    let manifest = std::fs::read_to_string(app.join("packages/notes/manifest.ts")).unwrap();
    // The example's manifest has a client part already (its routes are in the default `routes/`): a second `client`
    // key would lose to it.
    let mounted = manifest.replace("client: {", "client: {\n        routes: 'pages',");
    assert_ne!(mounted, manifest);
    write(app, "packages/notes/manifest.ts", &mounted);
    write(app, "packages/notes/pages/index.tsx", "export default function N() { return null }\n");
}

/// RC4: a route file of the companion that imports a file of the JS package `notes` is `client_cross_package_import`;
/// the bytes of that file are in no output file. With the companion in the app and hoisted. The twin: the same build
/// without the import.
#[tokio::test]
async fn a_companion_cannot_import_a_js_package() {
    for layout in LAYOUTS {
        let client = client_app(layout);
        let out = ferrobase_testlog::private_tempdir();
        let web = out.path().join("web");
        let (output, result) = web_build(client.path(), &web);
        assert_eq!(output.status.code(), Some(0), "{layout:?}: {result}\nstderr: {}", stderr(&output));
        assert!(!texts(&web).is_empty(), "the good build wrote no file");
        let native = out.path().join("native");
        let output = native_build(client.path(), &native);
        assert_eq!(output.status.code(), Some(0), "{}\nstderr: {}", stdout(&output), stderr(&output));

        mount_notes_pages(client.path());
        write(client.path(), "packages/notes/routes/index.tsx", "export const secret = 'MARKER_NOTES_SECRET'\n");
        // The route file's id is its link path: `<modules>/@ferrobase/fbclient-client/routes/index.tsx`.
        let up = if layout == Layout::Hoisted { "../../../../app" } else { "../../../.." };
        write(
            &client.companion,
            "routes/index.tsx",
            &format!(
                "import {{ secret }} from '{up}/packages/notes/routes/index'\nexport default function FbclientIndex() {{ return secret }}\n"
            ),
        );
        let (output, result) = web_build(client.path(), &web);
        assert_ne!(output.status.code(), Some(0));
        assert_eq!(result["error"]["code"], "client_cross_package_import", "{layout:?}: {result}");
        let message = result["error"]["message"].as_str().unwrap();
        assert!(message.contains("fbclient") && message.contains("notes"), "{message}");
        assert_no_machine_path(&client, "the error", &result.to_string());
        assert_no_file_has(&web, "MARKER_NOTES_SECRET");

        let output = native_build(client.path(), &native);
        assert_ne!(output.status.code(), Some(0));
        assert!(stdout(&output).contains("client_cross_package_import"), "{}\nstderr: {}", stdout(&output), stderr(&output));
        assert_no_file_has(&native, "MARKER_NOTES_SECRET");
    }
}

/// The other way: a JS package that imports a file of the companion by its npm name is `package_not_a_peer` (spec
/// 14.4.3: the companion's npm name is in the map, with no entries, and `fbclient` is not a peer of `notes`), and a
/// companion that imports a file of the shell (`lib/`) is `client_cross_package_import` (ruling 7). The twin is RC1.
#[tokio::test]
async fn a_js_package_and_a_companion_keep_to_their_files() {
    let client = client_app(Layout::InApp);
    mount_notes_pages(client.path());
    write(
        client.path(),
        "packages/notes/pages/index.tsx",
        "import Main from '@ferrobase/fbclient-client/settings/main'\nexport default function N() { return Main() }\n",
    );
    let out = ferrobase_testlog::private_tempdir();
    let (output, result) = web_build(client.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "package_not_a_peer", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("notes") && message.contains("fbclient"), "{message}");

    let client = client_app(Layout::InApp);
    write(client.path(), "lib/shell-secret.ts", "export const secret = 'MARKER_SHELL_SECRET'\n");
    write(
        &client.companion,
        "routes/index.tsx",
        "import { secret } from '../../../../lib/shell-secret'\nexport default function FbclientIndex() { return secret }\n",
    );
    let web = out.path().join("shell");
    let (output, result) = web_build(client.path(), &web);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "client_cross_package_import", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains("the app"), "{message}");
    assert_no_file_has(&web, "MARKER_SHELL_SECRET");
}

/// Ruling 60: `serve` builds the app with the inactive `fbclient` mounted, and the API of the package answers 503
/// `package_inactive` (as `tests/rust_routes.rs` shows for `fbtest`).
#[test]
fn an_inactive_package_mounts_and_its_api_answers_503() {
    let client = client_app(Layout::InApp);
    let data = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        client.path().to_str().unwrap(),
        "--data",
        data.path().to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    let mut server = start_command(command.stderr(Stdio::piped()));
    let mut stderr = server.child.stderr.take().unwrap();
    let log = ferrobase_log::spawn_thread(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let answer = match ureq::get(&format!("{}/api/fbclient/anything", server.url)).call() {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(code, response)) => (code, response.into_string().unwrap()),
        Err(error) => panic!("{error}"),
    };
    drop(server);
    let log = log.join().unwrap();
    let (status, body) = answer;
    assert_eq!(status, 503, "{body}\n{log}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["error"]["code"], "package_inactive", "{body}");
    assert_eq!(body["error"]["missing"], json!(["pkg.fbclient.token"]), "{body}");
}
