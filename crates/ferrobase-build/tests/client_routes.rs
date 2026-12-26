//! The routes of the packages in the web, native and dev builds (plan 4e, Task 4, rulings 5, 31 and 32): each package
//! with `routes` is mounted at `/<package>/`, and a route file that is server code or outside its directory is refused.
use crate::native_app;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{DevOptions, DevWeb, LazyError};
use ferrobase_build::{
    BuildError, BuildOptions, Bytecode, Cancel, ClientPackage, CompileWatch, DevNative, NativeOptions, Platform, build_native, build_web,
};
use native_app::{App, options};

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

/// The two routes of the package `notes` in `dir` (a directory of the package, `routes/` by default).
fn write_notes_routes(dir: &Path, routes: &str) {
    write(dir, &format!("{routes}/index.tsx"), "export default function Index() { return 'MARKER_NOTES_INDEX' }\n");
    write(dir, &format!("{routes}/[id].tsx"), "export default function Note() { return 'MARKER_NOTES_ID' }\n");
}

/// The package `notes` of `app`, with the routes directory `routes`.
fn notes(app: &Path, routes: &str) -> ClientPackage {
    ClientPackage {
        name: "notes".into(),
        version: "1.0.0".into(),
        dir: app.join("packages/notes"),
        companion: None,
        companion_missing: None,
        routes: Some(routes.into()),
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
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

/// The text of each file below `dir`.
fn texts(dir: &Path) -> Vec<(PathBuf, String)> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().to_path_buf(), String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into_owned()))
        .collect()
}

fn assert_no_file_has(dir: &Path, marker: &str) {
    for (path, text) in texts(dir) {
        assert!(!text.contains(marker), "{} has {marker}", path.display());
    }
}

/// The `build.json` of a web build of `app` with `packages` on the watch: its routes and the text of its entry chunk.
async fn web_build(app: &Path, packages: Vec<ClientPackage>) -> (tempfile::TempDir, BTreeMap<String, String>, String) {
    let out = ferrobase_testlog::private_tempdir();
    let watch = CompileWatch::default().with_client_packages(packages);
    let options = BuildOptions { minify: false, watch, ..Default::default() };
    if let Err(error) = build_web(app, out.path(), &options).await {
        panic!("the web build failed: {error:#}");
    }
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
    let routes: BTreeMap<String, String> = serde_json::from_value(manifest["routes"].clone()).unwrap();
    let entry = std::fs::read_to_string(out.path().join(manifest["entry"].as_str().unwrap())).unwrap();
    (out, routes, entry)
}

fn assert_has_the_notes_routes(out: &Path, routes: &BTreeMap<String, String>, entry: &str) {
    for (route, marker) in [("/notes/index", "MARKER_NOTES_INDEX"), ("/notes/[id]", "MARKER_NOTES_ID")] {
        let chunk = routes.get(route).unwrap_or_else(|| panic!("no route {route} in {routes:?}"));
        assert!(chunk.starts_with("assets/route-notes-") && chunk.ends_with(".js"), "{route}: {chunk}");
        let text = std::fs::read_to_string(out.join(chunk)).unwrap();
        assert!(text.contains(marker), "{route}: the chunk {chunk} has no {marker}");
        assert!(!entry.contains(marker), "{route}: the entry chunk has {marker}");
    }
    assert!(entry.contains("\"/app/notes/[id].tsx\""), "the entry has no key of the route: {entry}");
    assert!(entry.contains("\"/app/notes/index.tsx\""), "the entry has no key of the route: {entry}");
}

/// E1.
#[tokio::test]
async fn a_web_build_has_the_package_routes() {
    let (_dir, app) = web_app();
    write_notes_routes(&app.join("packages/notes"), "routes");
    let (out, routes, entry) = web_build(&app, vec![notes(&app, "routes")]).await;
    assert_has_the_notes_routes(out.path(), &routes, &entry);
    assert!(routes.contains_key("/index"), "{routes:?}");
}

/// E2.
#[tokio::test]
async fn no_packages_no_mount() {
    let (_dir, app) = web_app();
    write_notes_routes(&app.join("packages/notes"), "routes");
    let (out, routes, entry) = web_build(&app, Vec::new()).await;
    assert!(routes.contains_key("/index"), "{routes:?}");
    assert!(routes.keys().all(|route| !route.starts_with("/notes")), "{routes:?}");
    assert!(!entry.contains("/app/notes"), "{entry}");
    assert_no_file_has(out.path(), "MARKER_NOTES");
}

fn native_options(watch: CompileWatch) -> NativeOptions {
    NativeOptions {
        platform: Platform::Ios,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch,
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// The plain JavaScript of the native build of `app` into `dir`, or its error.
async fn native_build(app: &Path, packages: Vec<ClientPackage>, dir: &Path) -> Result<String, BuildError> {
    let options = native_options(CompileWatch::default().with_client_packages(packages));
    build_native(app, dir, &options).await?;
    Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap())
}

async fn native_bundle(app: &Path, packages: Vec<ClientPackage>) -> Result<String, BuildError> {
    native_bundle_on(Platform::Ios, app, packages).await
}

/// The plain JavaScript of the native build of `app` for `platform`, or its error.
async fn native_bundle_on(platform: Platform, app: &Path, packages: Vec<ClientPackage>) -> Result<String, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let options = NativeOptions { platform, ..native_options(CompileWatch::default().with_client_packages(packages)) };
    build_native(app, &dir, &options).await?;
    Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap())
}

/// A good build of `app` with no package into `dir` (so the output is not empty), then the refused build with `packages`
/// into the same directory: the error, with no file of the output holding `marker`. A failed build leaves the last good
/// output as it was, so a marker in any file would come from the refused build.
async fn native_refused(app: &Path, packages: Vec<ClientPackage>, marker: &str) -> BuildError {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    native_build(app, Vec::new(), &dir).await.unwrap();
    assert!(!texts(&dir).is_empty(), "the good build wrote no file");
    let Err(error) = native_build(app, packages, &dir).await else { panic!("the build mounted a refused file") };
    assert_no_file_has(&dir, marker);
    error
}

/// As `native_refused`, for the web build.
async fn web_refused(app: &Path, packages: Vec<ClientPackage>, marker: &str) -> BuildError {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("web");
    let good = BuildOptions { minify: false, ..Default::default() };
    build_web(app, &dir, &good).await.unwrap();
    assert!(!texts(&dir).is_empty(), "the good build wrote no file");
    let watch = CompileWatch::default().with_client_packages(packages);
    let options = BuildOptions { minify: false, watch, ..Default::default() };
    let Err(error) = build_web(app, &dir, &options).await else { panic!("the build mounted a refused file") };
    assert_no_file_has(&dir, marker);
    error
}

/// The first dev build must fail. (A dev build writes no output file, so no marker check applies; the build and native
/// twins check the output.)
async fn dev_refused(app: &Path, packages: Vec<ClientPackage>) -> Vec<ferrobase_build::Diagnostic> {
    let watch = CompileWatch::default().with_client_packages(packages);
    let (dev, first) = DevWeb::start(app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    let Err(errors) = first.build else { panic!("the dev build mounted a refused file") };
    dev.close().await.unwrap();
    errors
}

/// E3.
#[tokio::test]
async fn a_native_build_has_the_package_routes() {
    let app = App::new();
    write_notes_routes(&app.root.join("packages/notes"), "routes");
    assert!(app.read("packages/notes/routes/index.tsx").contains("MARKER_NOTES_INDEX"));
    let bundle = native_bundle(&app.root, vec![notes(&app.root, "routes")]).await.unwrap();
    assert!(bundle.contains("\"/app/notes/index.tsx\""), "the bundle has no key of the route");
    assert!(bundle.contains("\"/app/notes/[id].tsx\""), "the bundle has no key of the route");
    assert!(bundle.contains("MARKER_NOTES_INDEX") && bundle.contains("MARKER_NOTES_ID"), "the bundle has no route text");
    // The twin: with no package on the watch the same app has no mount.
    let plain = native_bundle(&app.root, Vec::new()).await.unwrap();
    assert!(!plain.contains("/app/notes/") && !plain.contains("MARKER_NOTES"), "a mount with no package");
}

/// E4, web: the routes directory of the package is its `server/` directory (server code), so the entry's import of
/// a route file is the first import of that file, and only the guard of the entry branch refuses it (ruling 32).
#[tokio::test]
async fn a_route_file_outside_its_directory_is_refused() {
    let (_dir, app) = web_app();
    write(&app, "packages/notes/server/index.tsx", "export default function S() { return 'MARKER_SERVER_ONLY' }\n");
    let error = web_refused(&app, vec![notes(&app, "server")], "MARKER_SERVER_ONLY").await;
    // The guard of `load` also refuses the file, as the importer "(no importer)"; the importer here is the entry's.
    assert!(
        matches!(&error, BuildError::ServerCodeImported { importer, import, .. }
            if importer == "virtual:one-entry" && import == "packages/notes/server/index.tsx"),
        "{error:?}"
    );
}

/// E4, native.
#[tokio::test]
async fn a_native_route_file_outside_its_directory_is_refused() {
    let app = App::new();
    write(&app.root, "packages/notes/server/index.tsx", "export default function S() { return 'MARKER_SERVER_ONLY' }\n");
    let error = native_refused(&app.root, vec![notes(&app.root, "server")], "MARKER_SERVER_ONLY").await;
    assert!(
        matches!(&error, BuildError::ServerCodeImported { importer, import, .. }
            if importer == "virtual:one-entry-native" && import == "packages/notes/server/index.tsx"),
        "{error:?}"
    );
}

/// The twin of E4 (ruling 31): the routes directory of the package is hidden (`.r`; `compile_js` refuses such a
/// directory, so the test names it in the `ClientPackage`), and only the package file rule of the entry refuses it.
#[tokio::test]
async fn a_route_file_in_a_hidden_directory_is_refused() {
    let (_dir, app) = web_app();
    write(&app, "packages/notes/.r/index.tsx", "export default function S() { return 'MARKER_HIDDEN_ROUTE' }\n");
    let error = web_refused(&app, vec![notes(&app, ".r")], "MARKER_HIDDEN_ROUTE").await;
    assert_eq!(error.code(), "file_refused", "{error}");
    assert!(error.to_string().contains("hidden"), "{error}");
}

/// The twin of E4, native.
#[tokio::test]
async fn a_native_route_file_in_a_hidden_directory_is_refused() {
    let app = App::new();
    write(&app.root, "packages/notes/.r/index.tsx", "export default function S() { return 'MARKER_HIDDEN_ROUTE' }\n");
    let error = native_refused(&app.root, vec![notes(&app.root, ".r")], "MARKER_HIDDEN_ROUTE").await;
    assert_eq!(error.code(), "file_refused", "{error}");
    assert!(error.to_string().contains("hidden"), "{error}");
}

/// E4, dev: a route file that is server code is refused by the guard of the entry's branch, with no page asking.
#[tokio::test]
async fn a_dev_route_file_that_is_server_code_is_refused() {
    let (_dir, app) = web_app();
    write(&app, "packages/notes/server/index.tsx", "export default function S() { return 'MARKER_SERVER_ONLY' }\n");
    let errors = dev_refused(&app, vec![notes(&app, "server")]).await;
    assert!(
        errors.iter().any(|error| error.code == "server_code_imported"
            && error.message.starts_with("virtual:one-entry imports packages/notes/server/index.tsx")),
        "{errors:#?}"
    );
}

/// The guard of `load` alone: the plain entry of a dev engine is no import, so no resolve hook judges it, and `load`
/// refuses the server file with the importer "(no importer)". Mutation-checked against `load`'s guard.
#[tokio::test]
async fn the_load_guard_refuses_a_server_file_that_no_import_named() {
    let (_dir, app) = web_app();
    write(&app, "packages/notes/server/index.ts", "export const secret = 'MARKER_SERVER_ONLY'\n");
    let (dev, first) = DevWeb::start_plain_for_tests(&app, "packages/notes/server/index.ts", DevOptions::default()).await.unwrap();
    let Err(errors) = first.build else { panic!("the dev build loaded server code") };
    assert_load_guard(&app, &errors);
    dev.close().await.unwrap();
}

/// The native twin of `the_load_guard_refuses_a_server_file_that_no_import_named`.
#[tokio::test]
async fn the_native_load_guard_refuses_a_server_file_that_no_import_named() {
    let app = App::new();
    app.write("packages/notes/server/index.ts", "export const secret = 'MARKER_SERVER_ONLY'\n");
    let (dev, first) = DevNative::start_plain_for_tests(&app.root, "packages/notes/server/index.ts", options(Platform::Ios)).await.unwrap();
    let Err(errors) = first.build else { panic!("the dev build loaded server code") };
    assert_load_guard(&app.root, &errors);
    dev.close().await.unwrap();
}

/// Final pass (Task 7): the hidden-file branch of the load guard names a file of a package linked from outside the app
/// by its path through the link, never by a path of this machine (a `../` path or the outside directory), on web and on
/// native.
#[tokio::test]
async fn the_load_guard_names_a_hidden_file_of_a_linked_package_through_the_link() {
    let (_dir, web) = web_app();
    let native = App::new();
    for (app, is_web) in [(web.as_path(), true), (native.root.as_path(), false)] {
        let outside = ferrobase_testlog::private_tempdir();
        let outside_dir = outside.path().canonicalize().unwrap();
        link_notes(app, &outside_dir);
        write(&outside_dir, "notes/.secret", "MARKER_HIDDEN_FILE");
        // The resolver follows the link, so the module id is the real path outside the app.
        let entry = "packages/notes/.secret";
        let watch = CompileWatch::default().with_client_packages(vec![notes(app, "routes")]);
        let errors = if is_web {
            let (dev, first) = DevWeb::start_plain_for_tests(app, entry, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
            dev.close().await.unwrap();
            first.build.err()
        } else {
            let options = ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) };
            let (dev, first) = DevNative::start_plain_for_tests(app, entry, options).await.unwrap();
            dev.close().await.unwrap();
            first.build.err()
        };
        let errors = errors.unwrap_or_else(|| panic!("web {is_web}: the dev build loaded a hidden file"));
        let text = format!("{errors:?}");
        assert!(text.contains("file_refused") && text.contains("packages/notes/.secret"), "web {is_web}: {text}");
        let outside_text = outside_dir.to_str().unwrap();
        assert!(!text.contains("../") && !text.contains(outside_text) && !text.contains("MARKER_HIDDEN_FILE"), "web {is_web}: {text}");
    }
}

/// The error of the guard of `load`: its importer is "(no importer)", the file is named relative to the app, and no
/// text of the file or path of this machine is in it.
fn assert_load_guard(app: &Path, errors: &[ferrobase_build::Diagnostic]) {
    let expected = "(no importer) imports packages/notes/server/index.ts:";
    assert!(errors.iter().any(|error| error.code == "server_code_imported" && error.message.starts_with(expected)), "{errors:#?}");
    let text = format!("{errors:?}");
    assert!(!text.contains("MARKER_SERVER_ONLY") && !text.contains(app.to_str().unwrap()) && !text.contains("../"), "{text}");
}

/// The dev proxy of a route file: a file that became a link after the first dev build is judged again when a page asks
/// for its chunk. A link to server code and a link to another file of the package are both refused.
#[tokio::test]
async fn a_route_file_that_became_a_link_is_refused_by_the_lazy_proxy() {
    for (target, marker, code) in [
        ("packages/notes/server/x.tsx", "MARKER_SERVER_ONLY", "server_code_imported"),
        ("packages/notes/lib/own.tsx", "MARKER_OWN_LIB", "file_refused"),
    ] {
        let (_dir, app) = web_app();
        write_notes_routes(&app.join("packages/notes"), "routes");
        write(&app, target, &format!("export default function X() {{ return '{marker}' }}\n"));
        let watch = CompileWatch::default().with_client_packages(vec![notes(&app, "routes")]);
        let (dev, first) = DevWeb::start(&app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
        assert!(first.build.is_ok(), "{:#?}", first.build.as_ref().err());
        let route = app.join("packages/notes/routes/index.tsx");
        std::fs::remove_file(&route).unwrap();
        std::os::unix::fs::symlink(app.join(target), &route).unwrap();
        dev.register_client("c1").await;
        let id = "packages/notes/routes/index.tsx?rolldown-lazy=1";
        let Err(error) = dev.lazy(id, "c1").await else { panic!("{target}: the lazy compile gave a refused file") };
        let text = format!("{error:?}");
        assert!(text.contains(code), "{target}: {text}");
        // The proxy branch judges the file as the entry's import: without it, a later hook judges the file with
        // another importer.
        assert!(text.contains("virtual:one-entry imports packages/notes/routes/index.tsx"), "{target}: {text}");
        assert!(!text.contains(marker), "{target}: {text}");
        dev.close().await.unwrap();
    }
}

/// A package whose routes directory is a link to a directory outside the app (a sibling repository).
fn link_notes(app: &Path, outside: &Path) {
    write_notes_routes(&outside.join("notes"), "routes");
    // The native fixture has a package `notes` of its own.
    let own = app.join("packages/notes");
    if own.exists() {
        std::fs::remove_dir_all(&own).unwrap();
    }
    std::fs::create_dir_all(app.join("packages")).unwrap();
    std::os::unix::fs::symlink(outside.join("notes"), app.join("packages/notes")).unwrap();
}

/// E5, web build.
#[tokio::test]
async fn a_linked_package_routes_build() {
    let (_dir, app) = web_app();
    let outside = ferrobase_testlog::private_tempdir();
    link_notes(&app, &outside.path().canonicalize().unwrap());
    let (out, routes, entry) = web_build(&app, vec![notes(&app, "routes")]).await;
    assert_has_the_notes_routes(out.path(), &routes, &entry);
    // The path in the table is the one through the link: no absolute path and no outside directory in the output.
    assert!(!entry.contains(outside.path().to_str().unwrap()), "{entry}");
}

/// E5, native build.
#[tokio::test]
async fn a_linked_package_routes_build_on_native() {
    let app = App::new();
    let outside = ferrobase_testlog::private_tempdir();
    link_notes(&app.root, &outside.path().canonicalize().unwrap());
    let bundle = native_bundle(&app.root, vec![notes(&app.root, "routes")]).await.unwrap();
    assert!(bundle.contains("\"/app/notes/index.tsx\"") && bundle.contains("\"/app/notes/[id].tsx\""), "the bundle has no key");
    assert!(bundle.contains("MARKER_NOTES_INDEX") && bundle.contains("MARKER_NOTES_ID"), "the bundle has no route text");
    assert!(!bundle.contains(outside.path().to_str().unwrap()), "the bundle names the outside directory");
}

/// E5, native dev.
#[tokio::test]
async fn a_linked_package_routes_build_in_dev_native() {
    let app = App::new();
    let outside = ferrobase_testlog::private_tempdir();
    link_notes(&app.root, &outside.path().canonicalize().unwrap());
    let watch = CompileWatch::default().with_client_packages(vec![notes(&app.root, "routes")]);
    let (dev, first) = DevNative::start(&app.root, ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) }).await.unwrap();
    let chunk = &first.build.as_ref().unwrap_or_else(|errors| panic!("{errors:#?}")).chunk;
    assert!(chunk.contains("\"/app/notes/index.tsx\""), "the first build has no mount");
    let text = dev.bundle().await.unwrap().build_text.clone();
    assert!(text.contains("MARKER_NOTES_INDEX") && text.contains("MARKER_NOTES_ID"), "the route text is not in the bundle");
    dev.close().await.unwrap();
}

/// E5, dev: the lazy id of the route of a linked package compiles to a chunk with the route's text.
#[tokio::test]
async fn a_linked_package_route_compiles_in_dev() {
    let (_dir, app) = web_app();
    let outside = ferrobase_testlog::private_tempdir();
    link_notes(&app, &outside.path().canonicalize().unwrap());
    let watch = CompileWatch::default().with_client_packages(vec![notes(&app, "routes")]);
    let (dev, first) = DevWeb::start(&app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    assert!(first.build.is_ok(), "{:#?}", first.build.as_ref().err());
    let id = "packages/notes/routes/index.tsx?rolldown-lazy=1";
    assert!(dev.lazy_ids().iter().any(|known| known == id), "{:?}", dev.lazy_ids());
    dev.register_client("c1").await;
    let lazy = dev.lazy(id, "c1").await.unwrap_or_else(|error| panic!("the lazy compile failed: {error:#?}"));
    assert!(lazy.code.contains("MARKER_NOTES_INDEX"), "{}", lazy.code);
    dev.close().await.unwrap();
}

/// The package `notes` with its directory `<outside>/notes`, outside the app and not linked into it (an operator
/// package, ruling 49 of plan 4e), with its two routes.
fn operator_notes(app: &Path, outside: &Path) -> ClientPackage {
    let dir = outside.join("notes");
    write_notes_routes(&dir, "routes");
    ClientPackage { dir, ..notes(app, "routes") }
}

/// Ruling 49 of plan 4e, dev web: each route of an operator package has a token in `lazy_ids()` (no path of the machine
/// and no `ferrobase:packages/file/…` name, which no page may ask for), and the lazy compile of each gives a chunk with
/// the route's text.
#[tokio::test]
async fn an_operator_package_route_compiles_in_dev() {
    let (_dir, app) = web_app();
    let outside = ferrobase_testlog::private_tempdir();
    let outside_dir = outside.path().canonicalize().unwrap();
    let watch = CompileWatch::default().with_client_packages(vec![operator_notes(&app, &outside_dir)]);
    let (dev, first) = DevWeb::start(&app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    assert!(first.build.is_ok(), "{:#?}", first.build.as_ref().err());
    let ids = dev.lazy_ids();
    assert!(ids.iter().all(|id| !id.contains(outside_dir.to_str().unwrap()) && !id.contains("ferrobase:")), "{ids:?}");
    let tokens: Vec<&String> = ids.iter().filter(|id| id.starts_with("@ext/")).collect();
    assert_eq!(tokens.len(), 2, "{ids:?}");
    dev.register_client("c1").await;
    let mut code = String::new();
    for id in tokens {
        let lazy = dev.lazy(id, "c1").await.unwrap_or_else(|error| panic!("the lazy compile of {id} failed: {error:#?}"));
        code.push_str(&lazy.code);
    }
    assert!(code.contains("MARKER_NOTES_INDEX") && code.contains("MARKER_NOTES_ID"), "{code}");
    assert!(!code.contains(outside_dir.to_str().unwrap()), "{code}");
    dev.close().await.unwrap();
}

/// The twin of native dev: the bundle of the dev engine has the mount and the text of the routes of an operator package,
/// and no path of its directory.
#[tokio::test]
async fn an_operator_package_route_loads_in_dev_native() {
    let app = App::new();
    let outside = ferrobase_testlog::private_tempdir();
    let outside_dir = outside.path().canonicalize().unwrap();
    // The native fixture has a package `notes` of its own.
    std::fs::remove_dir_all(app.root.join("packages/notes")).unwrap();
    let watch = CompileWatch::default().with_client_packages(vec![operator_notes(&app.root, &outside_dir)]);
    let (dev, first) = DevNative::start(&app.root, ferrobase_build::NativeDevOptions { watch, ..options(Platform::Ios) }).await.unwrap();
    let chunk = &first.build.as_ref().unwrap_or_else(|errors| panic!("{errors:#?}")).chunk;
    assert!(chunk.contains("\"/app/notes/index.tsx\""), "the first build has no mount");
    let text = dev.bundle().await.unwrap().build_text.clone();
    assert!(text.contains("MARKER_NOTES_INDEX") && text.contains("MARKER_NOTES_ID"), "the route text is not in the bundle");
    assert!(!text.contains(outside_dir.to_str().unwrap()), "the bundle names the outside directory");
    dev.close().await.unwrap();
}

/// E7: the entry of the native dev engine has the mount; a package that the watch gets later is mounted by the next
/// full build.
#[tokio::test]
async fn the_dev_native_entry_has_the_mount() {
    let app = App::new();
    write_notes_routes(&app.root.join("packages/notes"), "routes");
    let watch = CompileWatch::default().with_client_packages(vec![notes(&app.root, "routes")]);
    let (dev, first) =
        DevNative::start(&app.root, ferrobase_build::NativeDevOptions { watch: watch.clone(), ..options(Platform::Ios) }).await.unwrap();
    let chunk = &first.build.as_ref().unwrap_or_else(|errors| panic!("{errors:#?}")).chunk;
    assert!(chunk.contains("\"/app/notes/index.tsx\""), "the first build has no mount");
    assert!(dev.bundle().await.unwrap().build_text.contains("MARKER_NOTES_INDEX"), "the route text is not in the bundle");
    assert!(!chunk.contains("\"/app/other/index.tsx\""));

    app.write("packages/other/routes/index.tsx", "export default function O() { return 'MARKER_OTHER_INDEX' }\n");
    let mut other = notes(&app.root, "routes");
    other.name = "other".into();
    other.dir = app.root.join("packages/other");
    watch.set_client_packages(vec![notes(&app.root, "routes"), other]);
    let task = dev.full_build().await.unwrap();
    let chunk = &task.build.as_ref().unwrap_or_else(|errors| panic!("{errors:#?}")).chunk;
    assert!(chunk.contains("\"/app/notes/index.tsx\"") && chunk.contains("\"/app/other/index.tsx\""), "the second build has no new mount");
    let text = dev.bundle().await.unwrap().build_text.clone();
    assert!(text.contains("MARKER_OTHER_INDEX"), "the new route is not in the bundle");
    dev.close().await.unwrap();
}

// The mounts of `ferrobase.packageRoutes` (plan package-mounts, rulings 3, 5 and 8): one route table for web, native, dev
// web and dev native.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Web,
    Native,
    DevWeb,
    DevNative,
}

const WITH_DEV: [Mode; 4] = [Mode::Web, Mode::Native, Mode::DevWeb, Mode::DevNative];

/// The app of a mount test: its canonical root, and what keeps its directory.
struct Mounted {
    root: PathBuf,
    _keep: Box<dyn std::any::Any>,
}

/// The layouts of the shell that the mount tests write, with the marker of each. The native fixture keeps its own root
/// layout (its other pages need it); the web app gets one with `MARKER_ROOT_LAYOUT`.
const MOUNT_LAYOUTS: [(&str, &str); 3] =
    [("app/a/_layout.tsx", "MARKER_A_LAYOUT"), ("app/a/(app)/_layout.tsx", "MARKER_APP_LAYOUT"), ("app/p/_layout.tsx", "MARKER_P_LAYOUT")];

/// An app for `mode` with `{"packageRoutes": {"dir": "a/(app)", "publicDir": "p"}}`, the layouts of [`MOUNT_LAYOUTS`]
/// (with no `app/p/_layout.tsx` when not `public_layout`), the shell page `app/a/(app)/home.tsx`, and the package `notes`
/// with the route `x.tsx` and the public route `share/[id].tsx`.
fn mounted_app(mode: Mode, public_layout: bool) -> Mounted {
    let (root, keep): (PathBuf, Box<dyn std::any::Any>) = if matches!(mode, Mode::Native | Mode::DevNative) {
        let app = App::new();
        // The native fixture has a package `notes` of its own.
        std::fs::remove_dir_all(app.root.join("packages/notes")).unwrap();
        (app.root.clone(), Box::new(app))
    } else {
        let (dir, root) = web_app();
        write(&root, "app/_layout.tsx", "export default function Root() { return 'MARKER_ROOT_LAYOUT' }\n");
        (root, Box::new(dir))
    };
    let file = root.join("package.json");
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    json["ferrobase"]["packageRoutes"] = serde_json::json!({ "dir": "a/(app)", "publicDir": "p" });
    std::fs::write(&file, json.to_string()).unwrap();
    for (layout, marker) in MOUNT_LAYOUTS {
        if public_layout || layout != "app/p/_layout.tsx" {
            write(&root, layout, &format!("export default function L() {{ return '{marker}' }}\n"));
        }
    }
    write(&root, "app/a/(app)/home.tsx", "export default function Home() { return 'MARKER_APP_HOME' }\n");
    write(&root, "packages/notes/routes/x.tsx", "export default function X() { return 'MARKER_X' }\n");
    write(&root, "packages/notes/public-routes/share/[id].tsx", "export default function Share() { return 'MARKER_SHARE' }\n");
    Mounted { root, _keep: keep }
}

/// `notes` with `routes/` and `public-routes/`.
fn mounted_notes(app: &Path) -> ClientPackage {
    ClientPackage { public_routes: Some("public-routes".into()), ..notes(app, "routes") }
}

/// A build of a mount test: the text of its route table (the entry, or the native bundle), and the text of the module of
/// each layout of [`MOUNT_LAYOUTS`] that the build has, by its key.
struct MountBuild {
    table: String,
    layouts: BTreeMap<String, String>,
}

/// The modules of the layouts of [`MOUNT_LAYOUTS`] in the native bundle `bundle`, by the key that its route table maps to
/// each (M3 of the review of Task 2): the table entry `"/<key>": () => … (init_x(), x_exports)` names the module, whose
/// text runs from `var x_exports =` to `var init_x =`. A key that the table does not have is left out.
fn native_layouts(bundle: &str) -> BTreeMap<String, String> {
    let module = |key: &str| -> Option<String> {
        let line = bundle.lines().find(|line| line.trim_start().starts_with(&format!("\"/{key}\":")))?;
        let call = &line[line.rfind("(init_")? + 1..];
        let (init, rest) = call.split_once("(),")?;
        let exports = rest.trim_start().split(')').next()?;
        let start = bundle.find(&format!("var {exports} ="))?;
        let end = start + bundle[start..].find(&format!("var {init} ="))?;
        Some(bundle[start..end].to_string())
    };
    MOUNT_LAYOUTS.iter().filter_map(|(key, _)| Some(((*key).to_string(), module(key)?))).collect()
}

async fn mount_build(mode: Mode, platform: Platform, app: &Path, packages: Vec<ClientPackage>) -> MountBuild {
    let watch = CompileWatch::default().with_client_packages(packages.clone());
    match mode {
        Mode::Web => {
            let out = ferrobase_testlog::private_tempdir();
            let options = BuildOptions { minify: false, watch, ..Default::default() };
            build_web(app, out.path(), &options).await.unwrap_or_else(|error| panic!("web: {error:#}"));
            let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
            let table = std::fs::read_to_string(out.path().join(manifest["entry"].as_str().unwrap())).unwrap();
            let routes: BTreeMap<String, String> = serde_json::from_value(manifest["routes"].clone()).unwrap();
            // A route of `build.json` is One's name of the route: its key with no `app` and no extension.
            let layouts = MOUNT_LAYOUTS
                .iter()
                .filter_map(|(key, _)| {
                    let name = key.strip_prefix("app").and_then(|rest| rest.strip_suffix(".tsx")).unwrap();
                    let chunk = routes.get(name)?;
                    Some(((*key).to_string(), std::fs::read_to_string(out.path().join(chunk)).unwrap()))
                })
                .collect();
            MountBuild { table, layouts }
        }
        Mode::Native => {
            let bundle = native_bundle_on(platform, app, packages).await.unwrap_or_else(|error| panic!("native {platform}: {error:#}"));
            MountBuild { layouts: native_layouts(&bundle), table: bundle }
        }
        Mode::DevWeb => {
            let (dev, first) = DevWeb::start(app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
            let output = first.build.unwrap_or_else(|errors| panic!("dev web: {errors:#?}"));
            let table = String::from_utf8_lossy(&output.files[&output.entry]).into_owned();
            dev.register_client("c1").await;
            let mut layouts = BTreeMap::new();
            for (key, _) in MOUNT_LAYOUTS {
                match dev.lazy(&format!("{key}?rolldown-lazy=1"), "c1").await {
                    Ok(chunk) => {
                        layouts.insert(key.to_string(), chunk.code.clone());
                    }
                    Err(LazyError::Unknown) => {}
                    Err(LazyError::Failed(errors)) => panic!("dev web: {key}: {errors:#?}"),
                }
            }
            dev.close().await.unwrap();
            MountBuild { table, layouts }
        }
        Mode::DevNative => {
            let (dev, first) = DevNative::start(app, ferrobase_build::NativeDevOptions { watch, ..options(platform) }).await.unwrap();
            // The first chunk holds the route table and the modules.
            let table = first.build.as_ref().unwrap_or_else(|errors| panic!("dev native {platform}: {errors:#?}")).chunk.to_string();
            dev.close().await.unwrap();
            MountBuild { layouts: native_layouts(&table), table }
        }
    }
}

/// The keys of the route table in `text` (each string `"/app/…"`), without the first `/`.
fn table_keys(text: &str) -> BTreeSet<String> {
    text.match_indices("\"/app/").map(|(at, _)| text[at + 2..].chars().take_while(|c| *c != '"').collect()).collect()
}

/// The layouts that wrap the page `page` in One's router: the layout key of each directory that holds the key, outermost
/// first.
fn chain(keys: &BTreeSet<String>, page: &str) -> Vec<String> {
    let mut found: Vec<String> = keys
        .iter()
        .filter(|key| key.strip_suffix("_layout.tsx").is_some_and(|dir| dir.ends_with('/') && page.starts_with(dir)))
        .cloned()
        .collect();
    found.sort_by_key(String::len);
    found
}

/// Ruling 5 of plan package-mounts: with `dir` and `publicDir`, the key of a package route is below each directory of the
/// shell, on each platform and in dev.
#[tokio::test]
async fn a_package_mounts_below_the_app_dir() {
    // Each mode, and the native modes for Android too (M4 of the review of Task 2).
    let cases = WITH_DEV
        .map(|mode| (mode, Platform::Ios))
        .into_iter()
        .chain([(Mode::Native, Platform::Android), (Mode::DevNative, Platform::Android)]);
    for (mode, platform) in cases {
        let app = mounted_app(mode, true);
        let built = mount_build(mode, platform, &app.root, vec![mounted_notes(&app.root)]).await;
        let keys = table_keys(&built.table);
        for key in ["app/a/(app)/notes/x.tsx", "app/p/notes/share/[id].tsx"] {
            assert!(keys.contains(key), "{mode:?} {platform}: no key {key} in {keys:?}");
        }
        assert!(!keys.iter().any(|key| key.starts_with("app/notes/")), "{mode:?} {platform}: the old mount is in {keys:?}");
    }
}

/// Ruling 5 and Review Focus 6: the layouts of `app/a/(app)/` wrap a package page as they wrap a page of the shell there;
/// a public page has the layouts of `app/p/` only (no session layout). The module of each layout is in the build.
#[tokio::test]
async fn the_app_layouts_wrap_a_package_page() {
    let app_chain = ["app/_layout.tsx", "app/a/_layout.tsx", "app/a/(app)/_layout.tsx"].map(String::from);
    for mode in WITH_DEV {
        let app = mounted_app(mode, true);
        let built = mount_build(mode, Platform::Ios, &app.root, vec![mounted_notes(&app.root)]).await;
        let keys = table_keys(&built.table);
        for page in ["app/a/(app)/notes/x.tsx", "app/a/(app)/home.tsx", "app/p/notes/share/[id].tsx"] {
            assert!(keys.contains(page), "{mode:?}: no page {page} in {keys:?}");
        }
        assert_eq!(chain(&keys, "app/a/(app)/notes/x.tsx"), app_chain, "{mode:?}: {keys:?}");
        assert_eq!(chain(&keys, "app/a/(app)/home.tsx"), app_chain, "{mode:?}: {keys:?}");
        assert_eq!(chain(&keys, "app/p/notes/share/[id].tsx"), ["app/_layout.tsx", "app/p/_layout.tsx"], "{mode:?}: {keys:?}");
        for (layout, marker) in MOUNT_LAYOUTS {
            let text = built.layouts.get(layout).unwrap_or_else(|| panic!("{mode:?}: no module of {layout}"));
            assert!(text.contains(marker), "{mode:?}: the module of {layout} has no {marker}");
            // The text is the module of that layout only, not the whole bundle.
            for (other, other_marker) in MOUNT_LAYOUTS.iter().filter(|(other, _)| *other != layout) {
                assert!(!text.contains(other_marker), "{mode:?}: the module of {layout} has {other_marker} of {other}");
            }
        }

        // With no `app/p/_layout.tsx`, the root layout alone wraps the public page.
        let app = mounted_app(mode, false);
        let built = mount_build(mode, Platform::Ios, &app.root, vec![mounted_notes(&app.root)]).await;
        let keys = table_keys(&built.table);
        assert!(keys.contains("app/p/notes/share/[id].tsx"), "{mode:?}: no public page in {keys:?}");
        assert_eq!(chain(&keys, "app/p/notes/share/[id].tsx"), ["app/_layout.tsx"], "{mode:?}: {keys:?}");
    }
}

/// Ruling 8: a public route file is checked against its own directory. A link from `public-routes/` to a file of
/// `routes/` that comes after the first dev build is refused by the lazy proxy as a file outside the public routes
/// directory. In a build the scan refuses the link first (a route file cannot be a link).
#[tokio::test]
async fn a_public_route_file_outside_its_directory_is_refused() {
    let app = mounted_app(Mode::DevWeb, true);
    let watch = CompileWatch::default().with_client_packages(vec![mounted_notes(&app.root)]);
    let (dev, first) = DevWeb::start(&app.root, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    assert!(first.build.is_ok(), "{:#?}", first.build.as_ref().err());
    let public = app.root.join("packages/notes/public-routes/share/[id].tsx");
    std::fs::remove_file(&public).unwrap();
    std::os::unix::fs::symlink(app.root.join("packages/notes/routes/x.tsx"), &public).unwrap();
    dev.register_client("c1").await;
    let Err(error) = dev.lazy("packages/notes/public-routes/share/[id].tsx?rolldown-lazy=1", "c1").await else {
        panic!("the lazy compile gave a file of routes/ as a public route")
    };
    let text = format!("{error:?}");
    assert!(text.contains("file_refused") && text.contains("package notes"), "{text}");
    assert!(!text.contains("MARKER_X"), "{text}");
    dev.close().await.unwrap();

    let error = web_refused(&app.root, vec![mounted_notes(&app.root)], "MARKER_X").await;
    assert_eq!(error.code(), "invalid_route_file", "{error}");
}
