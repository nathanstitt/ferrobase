//! The routes of the packages in the web, native and dev builds (plan 4e, Task 4, rulings 5, 31 and 32): each package
//! with `routes` is mounted at `/<package>/`, and a route file that is server code or outside its directory is refused.
#[path = "support/native_app.rs"]
mod native_app;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{DevOptions, DevWeb};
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
    let dir = tempfile::tempdir().unwrap();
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
        companion_missing: None,
        routes: Some(routes.into()),
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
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
    let out = tempfile::tempdir().unwrap();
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

/// The plain JavaScript of the native build of `app`, or its error.
async fn native_bundle(app: &Path, packages: Vec<ClientPackage>) -> Result<String, BuildError> {
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().join("native");
    let options = native_options(CompileWatch::default().with_client_packages(packages));
    build_native(app, &dir, &options).await?;
    Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap())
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
    let out = tempfile::tempdir().unwrap();
    let watch = CompileWatch::default().with_client_packages(vec![notes(&app, "server")]);
    let options = BuildOptions { minify: false, watch, ..Default::default() };
    let Err(error) = build_web(&app, out.path(), &options).await else { panic!("the build mounted server code") };
    // The guard of `load` also refuses the file, as the importer "(no importer)"; the importer here is the entry's.
    assert!(
        matches!(&error, BuildError::ServerCodeImported { importer, import }
            if importer == "virtual:one-entry" && import == "packages/notes/server/index.tsx"),
        "{error:?}"
    );
    assert_no_file_has(out.path(), "MARKER_SERVER_ONLY");
}

/// E4, native.
#[tokio::test]
async fn a_native_route_file_outside_its_directory_is_refused() {
    let app = App::new();
    write(&app.root, "packages/notes/server/index.tsx", "export default function S() { return 'MARKER_SERVER_ONLY' }\n");
    let Err(error) = native_bundle(&app.root, vec![notes(&app.root, "server")]).await else { panic!("the build mounted server code") };
    assert!(
        matches!(&error, BuildError::ServerCodeImported { importer, import }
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
    let out = tempfile::tempdir().unwrap();
    let watch = CompileWatch::default().with_client_packages(vec![notes(&app, ".r")]);
    let options = BuildOptions { minify: false, watch, ..Default::default() };
    let Err(error) = build_web(&app, out.path(), &options).await else { panic!("the build mounted a hidden directory") };
    assert!(error.to_string().contains("hidden"), "{error}");
    assert_no_file_has(out.path(), "MARKER_HIDDEN_ROUTE");
}

/// The twin of E4, native.
#[tokio::test]
async fn a_native_route_file_in_a_hidden_directory_is_refused() {
    let app = App::new();
    write(&app.root, "packages/notes/.r/index.tsx", "export default function S() { return 'MARKER_HIDDEN_ROUTE' }\n");
    let Err(error) = native_bundle(&app.root, vec![notes(&app.root, ".r")]).await else { panic!("the build mounted a hidden directory") };
    assert!(error.to_string().contains("hidden"), "{error}");
}

/// E4, dev: a route file that is server code is refused by the guard of the entry's branch, with no page asking.
#[tokio::test]
async fn a_dev_route_file_that_is_server_code_is_refused() {
    let (_dir, app) = web_app();
    write(&app, "packages/notes/server/index.tsx", "export default function S() { return 'MARKER_SERVER_ONLY' }\n");
    let watch = CompileWatch::default().with_client_packages(vec![notes(&app, "server")]);
    let (dev, first) = DevWeb::start(&app, DevOptions { watch, ..DevOptions::default() }).await.unwrap();
    let Err(errors) = &first.build else { panic!("the dev build mounted server code") };
    assert!(
        errors.iter().any(|error| error.code == "server_code_imported"
            && error.message.starts_with("virtual:one-entry imports packages/notes/server/index.tsx")),
        "{errors:#?}"
    );
    dev.close().await.unwrap();
}

/// A package whose routes directory is a link to a directory outside the app (a sibling repository).
fn link_notes(app: &Path, outside: &Path) {
    write_notes_routes(&outside.join("notes"), "routes");
    std::fs::create_dir_all(app.join("packages")).unwrap();
    std::os::unix::fs::symlink(outside.join("notes"), app.join("packages/notes")).unwrap();
}

/// E5, web build.
#[tokio::test]
async fn a_linked_package_routes_build() {
    let (_dir, app) = web_app();
    let outside = tempfile::tempdir().unwrap();
    link_notes(&app, &outside.path().canonicalize().unwrap());
    let (out, routes, entry) = web_build(&app, vec![notes(&app, "routes")]).await;
    assert_has_the_notes_routes(out.path(), &routes, &entry);
    // The path in the table is the one through the link: no absolute path and no outside directory in the output.
    assert!(!entry.contains(outside.path().to_str().unwrap()), "{entry}");
}

/// E5, dev: the lazy id of the route of a linked package compiles to a chunk with the route's text.
#[tokio::test]
async fn a_linked_package_route_compiles_in_dev() {
    let (_dir, app) = web_app();
    let outside = tempfile::tempdir().unwrap();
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
    assert!(chunk.contains("MARKER_NOTES_INDEX") || dev.bundle().await.unwrap().build_text.contains("MARKER_NOTES_INDEX"));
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
