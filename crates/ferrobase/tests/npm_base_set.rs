//! npm packages of the base set (plan 4g, Task 12, ruling 20): an entry of `ferrobase.packages` with `@` or `/` names a
//! Ferrobase package that the package manager of the app installed into `node_modules`. Its manifest loads from that
//! directory, its name goes through each rule of a local package, `record_base_set` writes the source
//! `{"npm": <name>, "integrity": null}`, and `ferrobase types` writes nothing into `node_modules`.
//!
//! The fixture is `tests/fixtures/npm/app`: `packages/demo` and `node_modules/@acme/ferrobase-notes2` (the package
//! `notes2`, peer `demo: ^1`, a schema, a migration and one route). Each test copies it into a private directory and
//! links `node_modules/@ferrobase/client` to the client of the repository.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no network, no fixed port.
use crate::common;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use common::{EXAMPLE, copy_dir, exit_output, ferrobase, start_app};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/npm/app");
const NOTES2: &str = "node_modules/@acme/ferrobase-notes2";

/// A copy of the fixture app. Each entry of the example's `node_modules` (`@ferrobase/client` and what the web build
/// needs) is linked beside the fixture's `@acme` scope.
fn app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    install_app(app.path());
    app
}

/// The fixture app in `dir`, with the example's `node_modules` linked beside the fixture's `@acme` scope. A test that needs
/// the app in another place calls this and never copies an app that has the links: `copy_dir` follows a link, and the
/// `node_modules` of the example is some GB (a copy of it was 22 of the 23 seconds of a test).
fn install_app(dir: &Path) {
    copy_dir(Path::new(FIXTURE), dir);
    let example = Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap();
    for entry in std::fs::read_dir(&example).unwrap() {
        let name = entry.unwrap().file_name();
        assert_ne!(name, "@acme", "the example has no @acme scope");
        std::os::unix::fs::symlink(example.join(&name), dir.join("node_modules").join(&name)).unwrap();
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `ferrobase package check --app <app> --json`: the exit code and the JSON document.
fn check(app: &Path) -> (Option<i32>, Value) {
    let output = exit_output(&mut ferrobase(&["package", "check", "--app", text(app), "--json"]));
    let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!("not JSON ({error}): {}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    });
    (output.status.code(), value)
}

fn name_packages(app: &Path, names: &[&str]) {
    std::fs::write(app.join("package.json"), json!({ "ferrobase": { "packages": names } }).to_string()).unwrap();
}

/// Each file below `dir`, relative to it, sorted.
fn files_below(dir: &Path) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path);
            } else {
                found.insert(path.strip_prefix(dir).unwrap().to_path_buf());
            }
        }
    }
    found
}

/// Q6 (B6): the manifest of a package directory of the module tree (`<data>/packages/modules/<dir>@<v>/node_modules/
/// <name>/`, outside the app) loads with the app's `@ferrobase/client`; the name comes from the manifest, and an error
/// names the package and the label that the caller gives (the npm name, not the directory name).
#[tokio::test]
async fn a_manifest_loads_from_a_module_tree_directory() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let dir = data.path().join("packages/modules/@acme+ferrobase-notes2@1.0.0/node_modules/@acme/ferrobase-notes2");
    copy_dir(&app.path().join(NOTES2), &dir);
    let npm = "@acme/ferrobase-notes2";
    let label = "modules/@acme+ferrobase-notes2@1.0.0/manifest.ts";
    let manifest = ferrobase::manifest::load_manifest_dir(app.path(), &dir, npm, label).await.unwrap();
    assert_eq!((manifest.name.as_str(), manifest.version.as_str()), ("notes2", "1.0.0"));
    assert_eq!(manifest.peer_versions.get("demo").map(String::as_str), Some("^1"));

    let refused = |error: anyhow::Error| {
        let typed = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<ferrobase_packages::manifest::ManifestError>())
            .unwrap_or_else(|| panic!("no ManifestError in {error:#}"))
            .clone();
        (typed.code, typed.package, typed.file)
    };
    let manifest = dir.join("manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, "export default {\n").unwrap();
    let error = ferrobase::manifest::load_manifest_dir(app.path(), &dir, npm, label).await.unwrap_err();
    assert_eq!(refused(error), ("manifest_bundle_failed", npm.to_string(), label.to_string()));

    std::fs::write(&manifest, "export default (() => {\n    throw new Error('no')\n})()\n").unwrap();
    let error = ferrobase::manifest::load_manifest_dir(app.path(), &dir, npm, label).await.unwrap_err();
    assert_eq!(refused(error), ("manifest_eval", npm.to_string(), label.to_string()));

    std::fs::write(&manifest, text.replace("name: 'notes2'", "name: 'Notes2'")).unwrap();
    let error = ferrobase::manifest::load_manifest_dir(app.path(), &dir, npm, label).await.unwrap_err();
    assert_eq!(refused(error), ("manifest_name", npm.to_string(), label.to_string()));
}

/// Q7 (B7): the schema of a package under `<app>/node_modules` and under `<data>/packages/modules` resolves
/// `@ferrobase/client/schema` from the app root.
#[tokio::test]
async fn an_npm_package_schema_builds() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let modules = data.path().join("packages/modules/@acme+ferrobase-notes2@1.0.0/node_modules/@acme/ferrobase-notes2");
    copy_dir(&app.path().join(NOTES2), &modules);
    for dir in [app.path().join(NOTES2), modules] {
        let bundle = ferrobase_build::build_schema_bundle_at(&dir.join("schema.ts"), app.path())
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
        let json = ferrobase_js::evaluate_pure(&bundle, ferrobase_js::LOAD_LIMIT).unwrap();
        assert!(json.contains("\"notes\""), "{json}");
    }
}

/// BS1: the npm name of the base set loads in order after its peer, serves its route, and `_packages` has its row with
/// origin `app`, the npm source with no integrity, and the grants that its manifest asks (4f ruling 10).
#[test]
fn an_npm_name_of_the_base_set_loads() {
    let app = app();
    let (code, value) = check(app.path());
    assert_eq!(code, Some(0), "{value}");
    assert_eq!(value["order"], json!(["demo", "notes2"]), "{value}");
    let notes2 = value["packages"].as_array().unwrap().iter().find(|package| package["name"] == "notes2").cloned();
    assert_eq!(notes2, Some(json!({"name": "notes2", "kind": "js", "source": {"npm": "@acme/ferrobase-notes2", "integrity": null}})));

    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    let response = ureq::get(&format!("{}/api/notes2/sql", server.url)).call().unwrap();
    let answer: Value = serde_json::from_str(&response.into_string().unwrap()).unwrap();
    assert_eq!(answer, json!({ "n": 1 }), "the route of the npm package answers, with its sql grant");

    let output = exit_output(&mut ferrobase(&["package", "list", "--data", text(data.path()), "--json"]));
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let list: Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = list["packages"].as_array().unwrap();
    assert!(!rows.is_empty(), "{list}");
    let row = rows.iter().find(|row| row["name"] == "notes2").unwrap_or_else(|| panic!("no row notes2: {list}"));
    assert_eq!(row["origin"], "app", "{row}");
    assert_eq!(row["kind"], "js", "{row}");
    assert_eq!(row["source"], json!({"npm": "@acme/ferrobase-notes2", "integrity": null}), "{row}");
    assert_eq!(row["grants"], json!({"fetch": [], "sql": true, "listen": []}), "{row}");
    // The twin: the local package keeps its local source.
    let demo = rows.iter().find(|row| row["name"] == "demo").unwrap_or_else(|| panic!("no row demo: {list}"));
    assert_eq!(demo["source"], json!({"local": "packages/demo"}), "{demo}");
    drop(server);
}

/// BS2: the refusals of an npm name of the base set, each with its code through `package check --json`. BS1 is the
/// twin that passes.
#[test]
fn refusals_of_the_base_set() {
    let failure = |app: &Path| {
        let (code, value) = check(app);
        assert_eq!(code, Some(1), "{value}");
        let failures = value["failures"].as_array().unwrap().clone();
        assert_eq!(failures.len(), 1, "{value}");
        failures[0].clone()
    };

    let missing = app();
    name_packages(missing.path(), &["@acme/missing"]);
    let refused = failure(missing.path());
    assert_eq!((refused["code"].as_str(), refused["package"].as_str()), (Some("npm_package_missing"), Some("@acme/missing")), "{refused}");

    let not_a_package = app();
    std::fs::remove_file(not_a_package.path().join(NOTES2).join("manifest.ts")).unwrap();
    let refused = failure(not_a_package.path());
    assert_eq!(refused["code"], "npm_not_a_package", "{refused}");
    assert!(refused["message"].as_str().unwrap().contains("node_modules/@acme/ferrobase-notes2"), "{refused}");

    let other_name = app();
    let package_json = other_name.path().join(NOTES2).join("package.json");
    std::fs::write(&package_json, r#"{"name": "@acme/other", "version": "1.0.0"}"#).unwrap();
    let refused = failure(other_name.path());
    assert_eq!(refused["code"], "npm_package_missing", "a package.json with another name: {refused}");

    let taken = app();
    let manifest = taken.path().join(NOTES2).join("manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let renamed = text.replace("name: 'notes2'", "name: 'demo'").replace(", demo: '^1'", "");
    assert_ne!(text, renamed);
    std::fs::write(&manifest, renamed).unwrap();
    let refused = failure(taken.path());
    assert_eq!((refused["code"].as_str(), refused["package"].as_str()), (Some("package_name_taken"), Some("demo")), "{refused}");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("packages/demo") && message.contains("node_modules/@acme/ferrobase-notes2"), "{refused}");

    let reserved = app();
    let manifest = reserved.path().join(NOTES2).join("manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("name: 'notes2'", "name: 'fbtest'")).unwrap();
    let refused = failure(reserved.path());
    assert_eq!(refused["code"], "package_name_reserved_by_binary", "{refused}");

    let bad_name = app();
    name_packages(bad_name.path(), &["@acme/../x"]);
    let refused = failure(bad_name.path());
    assert_eq!(refused["code"], "npm_name", "{refused}");

    // A manifest that does not build is named by the npm name and its file in node_modules.
    let broken = app();
    std::fs::write(broken.path().join(NOTES2).join("manifest.ts"), "export default {\n").unwrap();
    let refused = failure(broken.path());
    assert_eq!(
        (refused["code"].as_str(), refused["package"].as_str()),
        (Some("manifest_bundle_failed"), Some("@acme/ferrobase-notes2")),
        "{refused}"
    );
    assert!(refused["message"].as_str().unwrap().starts_with("node_modules/@acme/ferrobase-notes2/manifest.ts"), "{refused}");
}

/// The generated types of a local package whose peer is an npm package import the peer's schema from its directory in
/// `node_modules`: the path of the import is a file.
#[test]
fn types_import_an_npm_peer_from_its_directory() {
    let app = app();
    let notes2 = app.path().join(NOTES2).join("manifest.ts");
    let original = std::fs::read_to_string(&notes2).unwrap();
    std::fs::write(&notes2, original.replace(", demo: '^1'", "")).unwrap();
    let demo = app.path().join("packages/demo/manifest.ts");
    let original = std::fs::read_to_string(&demo).unwrap();
    let changed = original.replace("peerVersions: { ferrobase: '*' }", "peerVersions: { ferrobase: '*', notes2: '^1' }");
    assert_ne!(original, changed);
    std::fs::write(&demo, changed).unwrap();
    std::fs::create_dir_all(app.path().join("packages/demo/server")).unwrap();
    std::fs::write(app.path().join("packages/demo/server/index.ts"), "import {} from 'ferrobase:server'\n").unwrap();

    let output = exit_output(&mut ferrobase(&["types", "--app", text(app.path())]));
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let server = app.path().join("packages/demo/server");
    let env = std::fs::read_to_string(server.join("ferrobase-env.d.ts")).unwrap();
    let imports: Vec<&str> = env.lines().filter(|line| line.starts_with("import type ")).collect();
    assert_eq!(imports.len(), 2, "demo and notes2: {env}");
    for line in imports {
        let path = line.split('\'').nth(1).unwrap_or_else(|| panic!("no quoted path: {line}"));
        assert!(lexical_join(&server, &format!("{path}.ts")).is_file(), "{line} names no file from {}", server.display());
    }
    assert!(env.contains("notes2: typeof notes2"), "{env}");
}

/// The slot files import the type of a slot of an npm package from its directory in `node_modules`: the app file and the
/// file of a local package that gives an entry. Nothing is written into `node_modules`.
#[test]
fn slot_types_import_an_npm_definer_from_its_directory() {
    let app = app();
    let notes2 = app.path().join(NOTES2);
    let original = std::fs::read_to_string(notes2.join("manifest.ts")).unwrap();
    let changed = original.replace(", demo: '^1'", "").replace(
        "capabilities: { sql: true },",
        "capabilities: { sql: true },\n    client: { slotTypes: { finders: 'lib/find#Finder' } },",
    );
    assert!(changed.contains("slotTypes") && !changed.contains("demo"), "the fixture manifest changed");
    std::fs::write(notes2.join("manifest.ts"), changed).unwrap();
    std::fs::create_dir_all(notes2.join("lib")).unwrap();
    std::fs::write(notes2.join("lib/find.ts"), "export interface Finder {\n    find(): string\n}\n").unwrap();
    let demo = app.path().join("packages/demo/manifest.ts");
    let original = std::fs::read_to_string(&demo).unwrap();
    let changed = original.replace(
        "peerVersions: { ferrobase: '*' }",
        "peerVersions: { ferrobase: '*', notes2: '^1' },\n    client: { slots: { 'notes2.finders': 'lib/f' } }",
    );
    assert_ne!(original, changed);
    std::fs::write(&demo, changed).unwrap();
    let before = files_below(&notes2);

    let output = exit_output(&mut ferrobase(&["types", "--app", text(app.path())]));
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let import = |file: &Path| -> String {
        let text = std::fs::read_to_string(file).unwrap();
        let line = text.lines().find(|line| line.starts_with("import type { Finder as T0 } from ")).unwrap_or_else(|| panic!("{text}"));
        line.split('\'').nth(1).unwrap().to_string()
    };
    let from_app = import(&app.path().join("ferrobase-slots.ts"));
    assert_eq!(from_app, "./node_modules/@acme/ferrobase-notes2/lib/find.ts");
    let demo_dir = app.path().join("packages/demo");
    let from_demo = import(&demo_dir.join("ferrobase-slots.ts"));
    assert_eq!(from_demo, "../../node_modules/@acme/ferrobase-notes2/lib/find.ts");
    assert!(lexical_join(&demo_dir, &from_demo).is_file());
    assert_eq!(files_below(&notes2), before, "a file was written into node_modules");
}

/// `dir` joined with the relative import `path`, with each `..` taken off the text (as TypeScript resolves an import
/// from the importer's path), not by the file system (which goes to the parent of a link's target).
fn lexical_join(dir: &Path, path: &str) -> PathBuf {
    let mut joined = dir.to_path_buf();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." => assert!(joined.pop(), "{path} leaves the root from {}", dir.display()),
            name => joined.push(name),
        }
    }
    joined
}

/// The imports of the generated types are computed from the lexical paths: here the app is reached through a link
/// (`applink` → `real/app`), its peer `notes2` is an npm package of the app and its peer `extra` is a local operator
/// package outside the app. Each import, resolved from the owner's lexical `server` directory, names a file; each
/// starts with `./` or `../`.
#[tokio::test]
async fn types_imports_follow_the_lexical_paths() {
    let root = ferrobase_testlog::private_tempdir();
    let real = root.path().join("real");
    install_app(&real.join("app"));
    let linked = root.path().join("applink");
    std::os::unix::fs::symlink(real.join("app"), &linked).unwrap();

    let notes2 = linked.join(NOTES2).join("manifest.ts");
    let original = std::fs::read_to_string(&notes2).unwrap();
    std::fs::write(&notes2, original.replace(", demo: '^1'", "")).unwrap();
    let demo = linked.join("packages/demo/manifest.ts");
    let original = std::fs::read_to_string(&demo).unwrap();
    let changed = original.replace("peerVersions: { ferrobase: '*' }", "peerVersions: { ferrobase: '*', notes2: '^1', extra: '^1' }");
    assert_ne!(original, changed);
    std::fs::write(&demo, changed).unwrap();

    let extra = root.path().join("extra");
    std::fs::create_dir_all(&extra).unwrap();
    std::fs::write(
        extra.join("manifest.ts"),
        "import { defineManifest } from '@ferrobase/client/manifest'\n\nexport default defineManifest({\n    name: 'extra',\n    version: '1.0.0',\n    description: 'A local operator package outside the app',\n    peerVersions: { ferrobase: '*' },\n    schema: 'schema.ts',\n})\n",
    )
    .unwrap();
    std::fs::copy(linked.join(NOTES2).join("schema.ts"), extra.join("schema.ts")).unwrap();
    let row = ferrobase_data::PackageRow {
        name: "extra".to_string(),
        kind: "js".to_string(),
        origin: "operator".to_string(),
        version: "1.0.0".to_string(),
        source: json!({ "local": extra.to_str().unwrap() }).to_string(),
        manifest: "{}".to_string(),
        schema: None,
        grants: r#"{"fetch":[],"sql":false,"listen":[]}"#.to_string(),
        installed_at: 0,
        updated_at: 0,
    };
    let loaded = ferrobase::app::App::load_in(&linked, &linked, &ferrobase::core_package::ManagerRoles::NONE, Default::default(), &[row])
        .await
        .unwrap();
    let name = |text: &str| ferrobase_data::PackageName::parse(text).unwrap();
    let env = ferrobase::types_command::generated_types(&loaded, &name("demo")).unwrap().env;
    let imports: Vec<&str> = env.lines().filter(|line| line.starts_with("import type ")).collect();
    assert_eq!(imports.len(), 3, "demo, extra and notes2: {env}");
    let server = linked.join("packages/demo/server");
    for line in imports {
        let path = line.split('\'').nth(1).unwrap_or_else(|| panic!("no quoted path: {line}"));
        assert!(path.starts_with("./") || path.starts_with("../"), "{line}");
        let file = lexical_join(&server, &format!("{path}.ts"));
        assert!(file.is_file(), "{line} names {}, which is not a file", file.display());
    }
}

/// BS4: `ferrobase types` writes nothing under `node_modules`, and logs one `types_npm_package` line. The twin: the
/// local package with server code gets its files.
#[test]
fn types_skip_an_npm_package() {
    let app = app();
    std::fs::create_dir_all(app.path().join("packages/demo/server")).unwrap();
    std::fs::write(app.path().join("packages/demo/server/index.ts"), "import {} from 'ferrobase:server'\n").unwrap();
    let before = files_below(&app.path().join(NOTES2));
    assert!(!before.is_empty());
    let mut command = ferrobase(&["types", "--app", text(app.path())]);
    let output = exit_output(command.env("RUST_LOG", "ferrobase=info"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(files_below(&app.path().join(NOTES2)), before, "no file was written into node_modules");
    let lines: Vec<&str> = stderr.lines().filter(|line| line.contains("types_npm_package")).collect();
    assert_eq!(lines.len(), 1, "{stderr}");
    assert!(lines[0].contains("notes2"), "{}", lines[0]);
    assert!(app.path().join("packages/demo/server/ferrobase-env.d.ts").is_file(), "the twin: demo got its files");
}

/// The framework pins (ruling 5): the names of `dependencies` of the root `package.json` that `node_modules` holds,
/// with the version there.
#[test]
fn the_pins_are_the_root_dependencies_that_node_modules_holds() {
    let app = app();
    let package_json = json!({
        "dependencies": { "@acme/ferrobase-notes2": "^1", "left-pad": "^1" },
        "ferrobase": { "packages": ["@acme/ferrobase-notes2"] },
    });
    std::fs::write(app.path().join("package.json"), package_json.to_string()).unwrap();
    let pins = ferrobase::app::npm_pins(app.path()).unwrap();
    let found: Vec<(&str, &str)> = pins.iter().map(|pin| (pin.name.as_str(), pin.version.as_str())).collect();
    assert_eq!(found, [("@acme/ferrobase-notes2", "1.0.0")]);
}

/// The client part of an npm package of the base set (plans 4e and 4g): a package manager with a store (pnpm) links
/// `node_modules/<npm>` to its store, and the client build reads the package through that link (ruling 38 of plan 4e),
/// never through the place in the store. Its routes mount at `/<name>/`.
#[tokio::test]
async fn the_client_part_of_an_npm_package_of_the_base_set_goes_through_its_link() {
    let app = app();
    let link = app.path().join(NOTES2);
    // The app's `.pnpm` is a link to the example's store; the store of this app is a directory of its own.
    let pnpm = app.path().join("node_modules/.pnpm");
    std::fs::remove_file(&pnpm).unwrap();
    let store = pnpm.join("@acme+ferrobase-notes2@1.0.0/node_modules/@acme/ferrobase-notes2");
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    std::fs::rename(&link, &store).unwrap();
    std::os::unix::fs::symlink(&store, &link).unwrap();
    std::fs::create_dir_all(store.join("routes")).unwrap();
    std::fs::write(store.join("routes/index.tsx"), "export default function Index() { return 'MARKER_NOTES2_INDEX' }\n").unwrap();
    std::fs::create_dir_all(app.path().join("app")).unwrap();
    std::fs::write(app.path().join("app/index.tsx"), "export default function Home() { return 'MARKER_SHELL_HOME' }\n").unwrap();

    let rust = ferrobase::rust_packages::compiled_in().unwrap();
    let loaded = ferrobase::app::App::load(app.path(), &ferrobase::core_package::ManagerRoles::NONE, rust).await.unwrap();
    let packages = loaded.client_packages();
    let notes2 = packages.iter().find(|package| package.name == "notes2").unwrap_or_else(|| panic!("no notes2"));
    assert_eq!(notes2.dir, link, "the directory is the link path, not the place in the store");
    assert_eq!(notes2.routes.as_deref(), Some("routes"));

    let out = ferrobase_testlog::private_tempdir();
    let watch = ferrobase_build::CompileWatch::default().with_client_packages(packages);
    let options = ferrobase_build::BuildOptions { minify: false, watch, ..Default::default() };
    let canonical = app.path().canonicalize().unwrap();
    if let Err(error) = ferrobase_build::build_web(&canonical, out.path(), &options).await {
        panic!("the web build failed: {error:#}");
    }
    let manifest: Value = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
    let entry = std::fs::read_to_string(out.path().join(manifest["entry"].as_str().unwrap())).unwrap();
    assert!(entry.contains("\"/app/notes2/index.tsx\""), "the entry has no key of the route");
    let routes = manifest["routes"].as_object().unwrap();
    let chunk = routes["/notes2/index"].as_str().unwrap_or_else(|| panic!("no route /notes2/index in {routes:?}"));
    let text = std::fs::read_to_string(out.path().join(chunk)).unwrap();
    assert!(text.contains("MARKER_NOTES2_INDEX"), "the chunk {chunk} has no route text");
}
