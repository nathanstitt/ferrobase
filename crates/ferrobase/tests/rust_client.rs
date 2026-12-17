//! The client parts of a Rust package (plan 4e, Task 11, rulings 3, 38, 39 and 60): the test package `fbclient` has its
//! routes, a settings screen and a help topic in the companion npm package `@ferrobase/fbclient-client`
//! (`tests/fixtures/fbclient-client`), which each test copies into the `node_modules` of its app.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. A command is waited on by its exit.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Output,
};

// The binary `ferrobase` of a test run has the feature `pkg-fbtest`, so it holds `fbclient`.
use common::{EXAMPLE, copy_dir, exit_output, ferrobase};
use ferrobase::app::App;
use ferrobase_build::{
    BuildError, BuildOptions, Bytecode, Cancel, ClientPackage, CompileWatch, DevNative, NativeDevOptions, NativeOptions, Platform,
    dev::{DevOptions, DevWeb},
};
use serde_json::{Value, json};

const COMPANION: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fbclient-client");
const NPM: &str = "@ferrobase/fbclient-client";

/// A copy of the example that installs `fbclient` (`ferrobase.packages`), in a directory of mode 0700. Its
/// `node_modules` is a directory of links to the example's, and the scope `@ferrobase` is a directory of its own, so that
/// the test can add the companion with no write into the example. With `companion`, the fixture is copied there.
fn client_app(companion: bool) -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    std::fs::set_permissions(app.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    let modules = app.path().join("node_modules");
    std::fs::create_dir_all(modules.join("@ferrobase")).unwrap();
    let example_modules = Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap();
    for entry in std::fs::read_dir(&example_modules).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "@ferrobase" {
            for scoped in std::fs::read_dir(entry.path()).unwrap() {
                let scoped = scoped.unwrap();
                std::os::unix::fs::symlink(scoped.path(), modules.join("@ferrobase").join(scoped.file_name())).unwrap();
            }
        } else {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
    if companion {
        copy_dir(Path::new(COMPANION), &companion_dir(app.path()));
    }
    // A shell page that reads `ferrobase:packages`, as a navigation bar does, so that the module is in the bundle.
    write(
        app.path(),
        "app/packages.tsx",
        "import { packages } from 'ferrobase:packages'\nexport default function Packages() { return JSON.stringify(packages) }\n",
    );
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbclient"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

fn companion_dir(app: &Path) -> PathBuf {
    app.join("node_modules").join(NPM)
}

fn write(app: &Path, file: &str, text: &str) {
    let path = app.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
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

async fn client_packages(app: &Path) -> Vec<ClientPackage> {
    App::load(app, &[], ferrobase::rust_packages::compiled_in().unwrap()).await.unwrap().client_packages()
}

/// RC1: the routes of the companion mount at `/fbclient/`, and `ferrobase:packages` lists the package, on the web and on
/// native. The package is inactive (its required secret `token` has no value): it mounts all the same (ruling 60).
#[tokio::test]
async fn a_rust_package_mounts_its_routes() {
    assert_eq!(ferrobase_pkg_fbtest::CLIENT_PROBE_DECL.required, ["token"], "the package must be inactive with no settings");
    let app = client_app(true);
    let packages = client_packages(app.path()).await;
    let fbclient = packages.iter().find(|package| package.name == "fbclient").expect("fbclient is a client package");
    assert_eq!(fbclient.dir, app.path().join("node_modules/@ferrobase/fbclient-client"), "the link path (ruling 38)");
    assert_eq!(fbclient.companion_missing, None);
    assert_eq!(fbclient.schema, None);
    assert_eq!(fbclient.required_peers, ["fbtest"]);
    assert_eq!(fbclient.routes.as_deref(), Some("routes"));
    assert_eq!(fbclient.help_tokens.get("fbclient-greeting").map(String::as_str), Some("pkg.fbclient.greeting"));
    // A Rust package with no client part (the peer fbtest) has no entry.
    assert!(packages.iter().all(|package| package.name != "fbtest"), "{packages:?}");

    let out = private_dir();
    let web = out.path().join("web");
    let (output, result) = web_build(app.path(), &web);
    assert_eq!(output.status.code(), Some(0), "{result}\nstderr: {}", stderr(&output));
    let manifest: Value = serde_json::from_slice(&std::fs::read(web.join("build.json")).unwrap()).unwrap();
    let chunk = manifest["routes"]["/fbclient/index"].as_str().unwrap_or_else(|| panic!("no route /fbclient/index: {manifest}"));
    assert!(std::fs::read_to_string(web.join(chunk)).unwrap().contains("MARKER_FBCLIENT_INDEX"), "{chunk}");
    let files = texts(&web);
    assert!(!files.is_empty());
    // The minifier may quote a text with any quote character.
    let listed: Vec<_> = files.iter().filter(|(path, text)| is_script(path) && text.contains("fbclient:about")).collect();
    assert!(!listed.is_empty(), "no chunk lists the help topic fbclient:about");
    assert!(listed.iter().any(|(_, text)| text.contains("label:`Test`")), "the chunk of ferrobase:packages has no nav label");
    let help: Vec<_> = files.iter().filter(|(_, text)| text.contains("{{fbclient-greeting}}")).collect();
    assert!(!help.is_empty(), "no chunk has the help text of the companion");
    // No path of this machine and no place in a store: the companion is named through its link path (ruling 38).
    let roots = [app.path().to_path_buf(), app.path().canonicalize().unwrap()];
    for (path, text) in &files {
        for root in &roots {
            assert!(!text.contains(root.to_str().unwrap()), "{} has the app path", path.display());
        }
        assert!(!text.contains(".pnpm/"), "{} has a store path", path.display());
    }

    let native = out.path().join("native");
    let output = native_build(app.path(), &native);
    assert_eq!(output.status.code(), Some(0), "{}\nstderr: {}", stdout(&output), stderr(&output));
    let bundle = std::fs::read_to_string(native.join("bundle.js")).unwrap();
    assert!(bundle.contains("\"/app/fbclient/index.tsx\""), "the native bundle has no key of the route");
    assert!(bundle.contains("MARKER_FBCLIENT_INDEX"), "the native bundle has no route text");
    assert!(bundle.contains("fbclient:about"), "the native bundle does not list the help topic");
    for root in &roots {
        assert!(!bundle.contains(root.to_str().unwrap()), "the native bundle has the app path");
    }
}

/// React Compiler reads the files of a companion as app code (ruling 7): a hook that is called on a condition in its route
/// is a function that the compiler skips, and the report names the file by its link path.
#[tokio::test]
async fn the_compiler_reads_the_companion() {
    let app = client_app(true);
    write(
        &companion_dir(app.path()),
        "routes/index.tsx",
        "import { useState } from 'react'\nexport default function FbclientIndex({ on }: { on: boolean }) {\n    if (on) {\n        useState(0)\n    }\n    return 'MARKER_FBCLIENT_INDEX'\n}\n",
    );
    let out = private_dir();
    let (output, result) = web_build(app.path(), &out.path().join("web"));
    assert_eq!(output.status.code(), Some(0), "{result}\nstderr: {}", stderr(&output));
    let report = &result["reactCompiler"];
    assert_eq!(report["state"], "on", "{report}");
    let skipped = report["skipped"].as_array().unwrap_or_else(|| panic!("no skipped list: {report}"));
    let file = "node_modules/@ferrobase/fbclient-client/routes/index.tsx";
    assert!(skipped.iter().any(|entry| entry["file"] == file), "the compiler did not read {file}: {report}");
}

/// RC1, the route table of dev: the source of a route of the companion is its link path, with no store hash (ruling
/// 38), and the native dev entry has the key of the route.
#[tokio::test]
async fn the_route_table_names_the_link_path() {
    let app = client_app(true);
    let packages = client_packages(app.path()).await;
    let watch = CompileWatch::default().with_client_packages(packages);
    let (dev, first) = DevWeb::start(app.path(), DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ids = dev.lazy_ids();
    dev.close().await.unwrap();
    assert!(!ids.is_empty());
    let route = "node_modules/@ferrobase/fbclient-client/routes/index.tsx";
    assert!(ids.iter().any(|id| id.starts_with(route)), "{ids:?}");
    assert!(ids.iter().all(|id| !id.contains(".pnpm") && !Path::new(id).is_absolute()), "{ids:?}");

    let (dev, first) = DevNative::start(app.path(), native_dev_options(watch)).await.unwrap();
    let chunk = &first.build.as_ref().unwrap_or_else(|errors| panic!("{errors:#?}")).chunk;
    assert!(chunk.contains("\"/app/fbclient/index.tsx\""), "the native dev entry has no mount");
    dev.close().await.unwrap();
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

/// RC2: with no companion in `node_modules`, each client build stops with `rust_client_missing` (web, native, dev web
/// and dev native), before the scan and before the native check (Task 10). The twin is RC1.
#[tokio::test]
async fn a_missing_companion_stops_the_build() {
    let app = client_app(false);
    let packages = client_packages(app.path()).await;
    let fbclient = packages.iter().find(|package| package.name == "fbclient").expect("fbclient is listed");
    assert_eq!(fbclient.companion_missing.as_deref(), Some(NPM));
    assert_eq!(fbclient.dir, app.path().join("node_modules/@ferrobase/fbclient-client"), "the link path, not an empty dir");

    // The command: its JSON error has the code and names the package and the companion.
    let out = private_dir();
    let (output, result) = web_build(app.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "rust_client_missing", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains(NPM), "{message}");
    let output = native_build(app.path(), &out.path().join("native"));
    assert_ne!(output.status.code(), Some(0));
    assert!(stdout(&output).contains("rust_client_missing"), "{}\nstderr: {}", stdout(&output), stderr(&output));

    // A native module that the app does not list comes after the companion (ruling 39).
    let mut with_module = packages.clone();
    for package in &mut with_module {
        package.native_modules = vec!["native-probe-unlisted".to_string()];
    }
    let watch = CompileWatch::default().with_client_packages(with_module.clone());
    let web_error = ferrobase_build::build_web(
        app.path(),
        &out.path().join("lib-web"),
        &BuildOptions { minify: false, watch: watch.clone(), ..Default::default() },
    )
    .await
    .unwrap_err();
    assert_client_missing(&web_error);
    let native_error =
        ferrobase_build::build_native(app.path(), &out.path().join("lib-native"), &native_options(with_module)).await.unwrap_err();
    assert_client_missing(&native_error);
    let Err(dev_error) = DevWeb::start(app.path(), DevOptions { watch: watch.clone(), ..DevOptions::default() }).await else {
        panic!("the dev web engine started with no companion");
    };
    assert_client_missing(&dev_error);
    let Err(dev_error) = DevNative::start(app.path(), native_dev_options(watch)).await else {
        panic!("the dev native engine started with no companion");
    };
    assert_client_missing(&dev_error);
    assert_no_file_has(out.path(), "MARKER_FBCLIENT");
}

/// RC2, a running dev engine: a full build after the companion went away stops the same way.
#[tokio::test]
async fn a_full_build_checks_the_companion() {
    let app = client_app(true);
    let packages = client_packages(app.path()).await;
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

    let watch = CompileWatch::default().with_client_packages(packages.clone());
    let (dev, first) = DevWeb::start(app.path(), DevOptions { watch: watch.clone(), ..DevOptions::default() }).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    watch.set_client_packages(gone.clone());
    let Err(error) = dev.full_build().await else { panic!("the web full build passed with no companion") };
    assert_client_missing(&error);
    dev.close().await.unwrap();

    let watch = CompileWatch::default().with_client_packages(packages);
    let (dev, first) = DevNative::start(app.path(), native_dev_options(watch.clone())).await.unwrap();
    first.build.unwrap_or_else(|errors| panic!("{errors:#?}"));
    watch.set_client_packages(gone);
    let Err(error) = dev.full_build().await else { panic!("the native full build passed with no companion") };
    assert_client_missing(&error);
    dev.close().await.unwrap();
}

/// RC2, the decl paths: a companion with no `routes` directory (or a `routes` that is a file) is `rust_client_path`
/// naming the package and the field, on the web and on native.
#[tokio::test]
async fn a_companion_without_its_routes_is_refused() {
    let app = client_app(true);
    std::fs::remove_dir_all(companion_dir(app.path()).join("routes")).unwrap();
    let out = private_dir();
    let (output, result) = web_build(app.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "rust_client_path", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains("routes"), "{message}");

    write(&companion_dir(app.path()), "routes", "not a directory\n");
    let packages = client_packages(app.path()).await;
    let error = ferrobase_build::build_native(app.path(), &out.path().join("native"), &native_options(packages.clone())).await.unwrap_err();
    match &error {
        BuildError::RustClientPath { package, field } => assert_eq!((package.as_str(), *field), ("fbclient", "routes")),
        other => panic!("expected rust_client_path, got {other:#}"),
    }
    // A `help` that leaves the companion through a link is refused the same way.
    std::fs::remove_file(companion_dir(app.path()).join("routes")).unwrap();
    copy_dir(&Path::new(COMPANION).join("routes"), &companion_dir(app.path()).join("routes"));
    let outside = private_dir();
    copy_dir(&Path::new(COMPANION).join("help"), &outside.path().join("help"));
    std::fs::remove_dir_all(companion_dir(app.path()).join("help")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("help"), companion_dir(app.path()).join("help")).unwrap();
    let error = ferrobase_build::build_native(app.path(), &out.path().join("native"), &native_options(packages)).await.unwrap_err();
    match &error {
        BuildError::RustClientPath { package, field } => assert_eq!((package.as_str(), *field), ("fbclient", "help")),
        other => panic!("expected rust_client_path, got {other:#}"),
    }
}

/// A settings component that the companion does not have names the companion's `package.json`: the decl is in the
/// binary, and `packages/fbclient/manifest.ts` does not exist.
#[tokio::test]
async fn a_missing_settings_component_names_the_companion() {
    let app = client_app(true);
    std::fs::remove_file(companion_dir(app.path()).join("settings/main.tsx")).unwrap();
    let out = private_dir();
    let (output, result) = web_build(app.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "settings_component_missing", "{result}");
    assert_eq!(result["error"]["file"], "node_modules/@ferrobase/fbclient-client/package.json", "{result}");
}

/// RC3: a shell route at the mount of the Rust package is `route_conflict_package`. The twin is RC1.
#[tokio::test]
async fn a_shell_route_at_the_rust_mount_is_refused() {
    let app = client_app(true);
    write(app.path(), "app/fbclient.tsx", "export default function Shell() { return 'MARKER_SHELL_FBCLIENT' }\n");
    let out = private_dir();
    let (output, result) = web_build(app.path(), &out.path().join("web"));
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "route_conflict_package", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains("app/fbclient.tsx"), "{message}");
}

/// The server-code guard holds for a companion: its route that imports `ferrobase:server` is refused. A `server/` file of
/// the companion is a plain client file (the guard knows only the server entries of JS packages), so the twin builds.
#[tokio::test]
async fn a_companion_cannot_import_server_code() {
    let app = client_app(true);
    write(&companion_dir(app.path()), "server/greeting.ts", "export const greeting = 'MARKER_COMPANION_SERVER_DIR'\n");
    write(
        &companion_dir(app.path()),
        "routes/index.tsx",
        "import { greeting } from '../server/greeting'\nexport default function FbclientIndex() { return greeting }\n",
    );
    let out = private_dir();
    let web = out.path().join("web");
    let (output, result) = web_build(app.path(), &web);
    assert_eq!(output.status.code(), Some(0), "{result}\nstderr: {}", stderr(&output));
    assert!(texts(&web).iter().any(|(_, text)| text.contains("MARKER_COMPANION_SERVER_DIR")));

    write(
        &companion_dir(app.path()),
        "routes/index.tsx",
        "import { db } from 'ferrobase:server'\nexport default function FbclientIndex() { return String(db) + 'MARKER_FBCLIENT_SERVER' }\n",
    );
    let (output, result) = web_build(app.path(), &web);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "server_code_imported", "{result}");
    assert_no_file_has(&web, "MARKER_FBCLIENT_SERVER");
}

/// RC4: a route file of the companion that imports a file of the JS package `notes` is `client_cross_package_import`;
/// the bytes of that file are in no output file. The twin: the same build without the import.
#[tokio::test]
async fn a_companion_cannot_import_a_js_package() {
    let app = client_app(true);
    let out = private_dir();
    let web = out.path().join("web");
    let (output, result) = web_build(app.path(), &web);
    assert_eq!(output.status.code(), Some(0), "{result}\nstderr: {}", stderr(&output));
    assert!(!texts(&web).is_empty(), "the good build wrote no file");
    let native = out.path().join("native");
    let output = native_build(app.path(), &native);
    assert_eq!(output.status.code(), Some(0), "{}\nstderr: {}", stdout(&output), stderr(&output));

    // `notes` mounts `pages/`, so its `routes/index.tsx` reaches a bundle only through the refused import.
    let manifest = std::fs::read_to_string(app.path().join("packages/notes/manifest.ts")).unwrap();
    let mounted = manifest.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    client: { routes: 'pages' },");
    assert_ne!(mounted, manifest);
    write(app.path(), "packages/notes/manifest.ts", &mounted);
    write(app.path(), "packages/notes/pages/index.tsx", "export default function N() { return null }\n");
    write(app.path(), "packages/notes/routes/index.tsx", "export const secret = 'MARKER_NOTES_SECRET'\n");
    write(
        &companion_dir(app.path()),
        "routes/index.tsx",
        "import { secret } from '../../../../packages/notes/routes/index'\nexport default function FbclientIndex() { return secret }\n",
    );
    let (output, result) = web_build(app.path(), &web);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(result["error"]["code"], "client_cross_package_import", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains("fbclient") && message.contains("notes"), "{message}");
    assert_no_file_has(&web, "MARKER_NOTES_SECRET");

    let output = native_build(app.path(), &native);
    assert_ne!(output.status.code(), Some(0));
    assert!(stdout(&output).contains("client_cross_package_import"), "{}\nstderr: {}", stdout(&output), stderr(&output));
    assert_no_file_has(&native, "MARKER_NOTES_SECRET");
}
