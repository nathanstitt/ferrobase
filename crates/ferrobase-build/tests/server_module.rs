//! The server module of the build: `<app>/packages/notes/server/index.ts` bundled into one ES module with its source map,
//! and the rules for the npm packages of the bundle (docs/specs/2026-12-06-js-runtime-3-design.md, sections 5.1 to 5.3).
//! These tests build one package, `notes` (`support/server_one.rs`); `server_packages.rs` builds several.
use std::path::{Path, PathBuf};

use ferrobase_build::BuildError;

use crate::server_one;
use server_one::{One, build_one, build_one_with};

fn crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn repo() -> PathBuf {
    crate_dir().join("../..").canonicalize().unwrap()
}

fn fixture(name: &str) -> PathBuf {
    let dir = crate_dir().join("tests").join(name);
    assert!(dir.join("packages/notes/server/index.ts").is_file(), "the fixture {name} has no packages/notes/server/index.ts");
    dir
}

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// An app in a temporary directory with the files `files` (path relative to the app, text).
fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    for (relative, text) in files {
        write(dir.path(), relative, text);
    }
    dir
}

/// As `app`, and `node_modules/@ferrobase/client` links to the repository's client, as `tests/schema.rs` links it.
fn app_with_client(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = app(files);
    std::fs::create_dir_all(dir.path().join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(repo().join("client"), dir.path().join("node_modules/@ferrobase/client")).unwrap();
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The `sources` of a source map.
fn sources(map: &str) -> Vec<String> {
    let map: serde_json::Value = serde_json::from_str(map).unwrap();
    map["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
}

async fn build(app: &Path) -> One {
    match build_one(app).await {
        Ok(module) => module,
        Err(error) => panic!("the build of {} failed: {error}", app.display()),
    }
}

async fn build_error(app: &Path) -> BuildError {
    match build_one(app).await {
        Ok(module) => panic!("the build of {} must fail; code:\n{}", app.display(), module.code),
        Err(error) => error,
    }
}

#[tokio::test]
async fn the_server_module_is_one_es_module_that_keeps_the_import_of_ferrobase_server() {
    let dir = app(&[
        (
            "packages/notes/server/index.ts",
            "import { hooks } from 'ferrobase:server'\nimport { tag } from './lib/tag'\nhooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => { record.title = tag(record.title) })\n",
        ),
        ("packages/notes/server/lib/tag.ts", "export const tag = (text: string): string => `[${text}]`\n"),
    ]);
    let module = build(dir.path()).await;
    assert!(
        module.code.contains("from \"ferrobase:server/notes\"") || module.code.contains("from 'ferrobase:server/notes'"),
        "{}",
        module.code
    );
    assert!(!module.code.contains(": string"), "the types are removed");
    let map: serde_json::Value = serde_json::from_str(&module.map).unwrap();
    let sources: Vec<&str> = map["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
    assert_eq!(sources, ["packages/notes/server/lib/tag.ts", "packages/notes/server/index.ts"]);
    assert!(map.get("sourcesContent").is_none());
    assert_eq!(map["version"], 3);
    assert!(module.warnings.is_empty(), "{:?}", module.warnings);
}

#[tokio::test]
async fn an_app_with_no_server_directory_gives_an_empty_module() {
    let dir = app(&[("app/index.tsx", "export default function Page() { return null }\n")]);
    let module = build(dir.path()).await;
    assert!(!module.code.contains("import"), "{}", module.code);
    assert!(!module.code.contains('('), "no call: {}", module.code);
    let map: serde_json::Value = serde_json::from_str(&module.map).unwrap();
    assert_eq!(map["version"], 3);
    assert!(map.get("sourcesContent").is_none());
}

/// Risk 7 of the spec: the bundle and its map, with `node_modules` in them, have the same bytes wherever the app is.
#[tokio::test]
async fn the_module_has_the_same_bytes_in_two_directories() {
    let root = ferrobase_testlog::private_tempdir();
    let first = root.path().join("a");
    let second = root.path().join("another/place/b");
    copy_tree(&fixture("fixture-server-pure"), &first);
    copy_tree(&fixture("fixture-server-pure"), &second);
    let one = build(&first).await;
    let two = build(&second).await;
    assert_eq!(one.code, two.code);
    assert_eq!(one.map, two.map);
    assert!(one.code.contains("note-"), "the CommonJS module is bundled: {}", one.code);
    assert!(one.code.contains("toLowerCase"), "the ES module is bundled: {}", one.code);
    assert!(!one.code.contains("not require"), "the `import` condition of the exports map is taken: {}", one.code);
    assert_eq!(
        sources(&one.map),
        ["node_modules/pure-esm/lib/index.mjs", "node_modules/pure-cjs/index.js", "packages/notes/server/index.ts"],
        "the order of execution, relative to the app"
    );
    let canonical = root.path().canonicalize().unwrap();
    for text in [&one.code, &one.map] {
        assert!(!text.contains(&*canonical.to_string_lossy()) && !text.contains(&*root.path().to_string_lossy()), "{text}");
    }

    // A package that the app links from outside it (the client, as the example links it), from two depths.
    let source = "import { eq } from '@ferrobase/client/filter'\nexport const open = eq('done', false)\n";
    let near = app_with_client(&[("packages/notes/server/index.ts", source)]);
    let far_root = ferrobase_testlog::private_tempdir();
    let far = far_root.path().join("one/two/three/app");
    copy_tree(near.path().join("packages/notes/server").as_path(), &far.join("packages/notes/server"));
    std::fs::create_dir_all(far.join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(repo().join("client"), far.join("node_modules/@ferrobase/client")).unwrap();
    let one = build(near.path()).await;
    let two = build(&far).await;
    assert_eq!(one.code, two.code);
    assert_eq!(one.map, two.map);
    assert!(!one.code.contains(&*repo().to_string_lossy()) && !one.code.contains("../"), "{}", one.code);
}

#[tokio::test]
async fn a_node_builtin_fails_and_names_the_module_and_the_chain() {
    let error = build_error(&fixture("fixture-server-builtin")).await;
    let BuildError::ServerNodeBuiltin { module, package, chain } = &error else { panic!("{error}") };
    assert_eq!(module, "node:fs");
    assert_eq!(package.as_deref(), Some("reads-fs"));
    assert_eq!(chain, &["packages/notes/server/index.ts", "node_modules/reads-fs/index.js"]);
    assert_eq!(chain[0], "packages/notes/server/index.ts");
    assert_eq!(error.code(), "server_node_builtin");
    let text = error.to_string();
    assert!(text.contains("node:fs") && text.contains("reads-fs") && text.contains("packages/notes/server/index.ts"), "{text}");

    // A bare name of the list with no such package: a built-in, imported by app code.
    let dir = app(&[("packages/notes/server/index.ts", "import { readFileSync } from 'fs'\nexport const read = readFileSync\n")]);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerNodeBuiltin { module, package: None, chain } if module == "fs" && chain == &["packages/notes/server/index.ts"]),
        "{error}"
    );
    // A `require()` in a CommonJS module of a package.
    let dir = app(&[
        ("packages/notes/server/index.ts", "import cp from 'spawns'\nexport const run = cp\n"),
        ("node_modules/spawns/package.json", "{\"name\": \"spawns\", \"main\": \"index.js\"}"),
        ("node_modules/spawns/index.js", "module.exports = require('child_process')\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerNodeBuiltin { module, package: Some(p), .. } if module == "child_process" && p == "spawns"),
        "{error}"
    );

    // A bare name of the list with a package of that name in node_modules: the package, no error.
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { EventEmitter } from 'events'\nexport const emitter = new EventEmitter()\n"),
        ("node_modules/events/package.json", "{\"name\": \"events\", \"version\": \"3.3.0\", \"main\": \"events.js\"}"),
        ("node_modules/events/events.js", "module.exports.EventEmitter = function EventEmitter() { this.listeners = [] }\n"),
    ]);
    let module = build(dir.path()).await;
    assert!(module.code.contains("this.listeners"), "the package events is bundled: {}", module.code);
    assert!(sources(&module.map).contains(&"node_modules/events/events.js".to_string()), "{:?}", sources(&module.map));
}

/// The runtime has no Node built-ins, so a package that has a Node entry (`main`, which reads `tty`) and a `browser` entry
/// (as `debug` has) builds from its `browser` entry. A `module` entry still wins over `browser`.
#[tokio::test]
async fn a_package_with_a_browser_entry_builds_from_it() {
    let dir = app(&[
        (
            "packages/notes/server/index.ts",
            "import tag from 'dual'\nimport lib from 'esm-and-browser'\nimport { other } from './other'\nexport const out = tag + lib + other\n",
        ),
        ("node_modules/dual/package.json", "{\"name\": \"dual\", \"main\": \"./node.js\", \"browser\": \"./browser.js\"}"),
        ("node_modules/dual/node.js", "module.exports = require('tty').isatty(1) ? 'node' : 'node'\n"),
        ("node_modules/dual/browser.js", "module.exports = 'dual-browser'\n"),
        (
            "node_modules/esm-and-browser/package.json",
            "{\"name\": \"esm-and-browser\", \"main\": \"./main.js\", \"module\": \"./module.js\", \"browser\": \"./browser.js\"}",
        ),
        ("node_modules/esm-and-browser/main.js", "module.exports = 'main-entry'\n"),
        ("node_modules/esm-and-browser/module.js", "export default 'module-entry'\n"),
        ("node_modules/esm-and-browser/browser.js", "module.exports = 'lib-browser'\n"),
        // An `exports` map with a `browser` condition before `default` (as `nanoid` has).
        ("packages/notes/server/other.ts", "import id from 'mapped'\nexport const other = id\n"),
        (
            "node_modules/mapped/package.json",
            "{\"name\": \"mapped\", \"exports\": {\".\": {\"browser\": \"./web.js\", \"default\": \"./node.js\"}}}",
        ),
        ("node_modules/mapped/node.js", "import { randomBytes } from 'node:crypto'\nexport default randomBytes\n"),
        ("node_modules/mapped/web.js", "export default 'mapped-browser'\n"),
    ]);
    let module = build(dir.path()).await;
    assert!(module.code.contains("dual-browser") && !module.code.contains("tty"), "{}", module.code);
    assert!(module.code.contains("mapped-browser"), "{}", module.code);
    assert!(
        module.code.contains("module-entry") && !module.code.contains("main-entry") && !module.code.contains("lib-browser"),
        "{}",
        module.code
    );
}

/// The object form of the `browser` field: a path that is remapped to another path, a bare module that is remapped to a
/// path, and a module that is stubbed with `false` (an empty module, so a Node built-in there is no error).
#[tokio::test]
async fn the_object_form_of_the_browser_field_remaps_and_stubs() {
    let dir = app(&[
        ("packages/notes/server/index.ts", "import remap from 'remap'\nexport const out = remap\n"),
        (
            "node_modules/remap/package.json",
            "{\"name\": \"remap\", \"main\": \"./index.js\", \"browser\": {\"./lib.js\": \"./lib-web.js\", \"fs\": false, \"./native.js\": false, \"shimmed\": \"./shim.js\"}}",
        ),
        (
            "node_modules/remap/index.js",
            "const lib = require('./lib.js')\nconst fs = require('fs')\nconst native = require('./native.js')\nconst shimmed = require('shimmed')\nmodule.exports = [lib, typeof fs, typeof native, shimmed].join()\n",
        ),
        ("node_modules/remap/lib.js", "module.exports = require('node:crypto') && 'lib-node'\n"),
        ("node_modules/remap/lib-web.js", "module.exports = 'lib-web'\n"),
        ("node_modules/remap/native.js", "module.exports = require('tty') && 'native-node'\n"),
        ("node_modules/remap/shim.js", "module.exports = 'shim-web'\n"),
    ]);
    let module = build(dir.path()).await;
    assert!(module.code.contains("lib-web") && module.code.contains("shim-web"), "{}", module.code);
    assert!(!module.code.contains("lib-node") && !module.code.contains("native-node"), "{}", module.code);
}

/// A remap of the `browser` field gets no way around the read rule: a target outside the package, and a file of another
/// package, are refused and the error names the path.
#[tokio::test]
async fn a_browser_remap_that_leaves_the_package_is_refused() {
    let escaping = app(&[
        ("packages/notes/server/index.ts", "import esc from 'esc'\nexport const out = esc\n"),
        ("node_modules/esc/package.json", "{\"name\": \"esc\", \"main\": \"./index.js\", \"browser\": {\"./a.js\": \"../../outside.js\"}}"),
        ("node_modules/esc/index.js", "module.exports = require('./a.js')\n"),
        ("node_modules/esc/a.js", "module.exports = 'a-node'\n"),
        ("outside.js", "module.exports = 'outside-file'\n"),
    ]);
    let error = build_error(escaping.path()).await;
    let text = error.to_string();
    assert!(text.contains("outside.js") && text.contains("outside the importing package's root"), "{error:?}: {text}");

    let crossing = app(&[
        ("packages/notes/server/index.ts", "import cross from 'cross'\nexport const out = cross\n"),
        ("node_modules/cross/package.json", "{\"name\": \"cross\", \"main\": \"./index.js\", \"browser\": {\"./x.js\": \"other-pkg\"}}"),
        ("node_modules/cross/index.js", "module.exports = require('./x.js')\n"),
        ("node_modules/cross/x.js", "module.exports = 'x-node'\n"),
        ("node_modules/other-pkg/package.json", "{\"name\": \"other-pkg\", \"main\": \"./index.js\"}"),
        ("node_modules/other-pkg/index.js", "module.exports = 'other-file'\n"),
    ]);
    let error = build_error(crossing.path()).await;
    let text = error.to_string();
    assert!(text.contains("node_modules/other-pkg/index.js") && text.contains("outside the importing package's root"), "{error:?}: {text}");
}

#[tokio::test]
async fn each_of_the_five_addon_checks_fails_with_its_name() {
    let cases = [
        ("fixture-server-addon-1", "import"),
        ("fixture-server-addon-2", "file"),
        ("fixture-server-addon-3", "binding.gyp"),
        ("fixture-server-addon-4", "gypfile"),
        ("fixture-server-addon-5", "dependency:node-gyp-build"),
    ];
    assert_eq!(cases.len(), 5);
    let mut checked = 0;
    for (index, (name, expected)) in cases.into_iter().enumerate() {
        let error = build_error(&fixture(name)).await;
        let BuildError::ServerNativeAddon { package, check, chain } = &error else { panic!("{name}: {error}") };
        assert_eq!(*check, expected, "{name}");
        assert_eq!(package, &format!("addon-{}", index + 1), "{name}");
        assert_eq!(chain.first().map(String::as_str), Some("packages/notes/server/index.ts"), "{name}");
        assert_eq!(chain.last(), Some(&format!("node_modules/addon-{}/index.js", index + 1)), "{name}");
        assert_eq!(error.code(), "server_native_addon");
        assert!(error.to_string().contains(expected), "{name}: {error}");
        checked += 1;
    }
    assert_eq!(checked, 5);
}

#[tokio::test]
async fn an_install_script_alone_is_a_warning_with_the_script_text() {
    let fixture = fixture("fixture-server-install-script");
    let marker = fixture.join("node_modules/has-postinstall/postinstall-ran.txt");
    assert!(!marker.exists(), "a marker of an earlier run is left at {}", marker.display());
    let module = build(&fixture).await;
    assert!(module.code.contains("(stamped)"), "{}", module.code);
    assert_eq!(module.warnings.len(), 1, "{:?}", module.warnings);
    let warning = &module.warnings[0];
    assert_eq!(warning.code, "server_install_script");
    assert_eq!(warning.file.as_deref(), Some("node_modules/has-postinstall/package.json"));
    for part in ["has-postinstall", "postinstall", "node write-marker.js", "Ferrobase did not run this script"] {
        assert!(warning.message.contains(part), "{part}: {}", warning.message);
    }
    assert!(!warning.message.contains("node test.js"), "only the install scripts: {}", warning.message);
    assert!(!marker.exists(), "the build ran the postinstall script");

    // A package with an install script and a native addon gets only the error.
    let dir = app(&[
        ("packages/notes/server/index.ts", "import value from 'both'\nexport const v = value\n"),
        (
            "node_modules/both/package.json",
            "{\"name\": \"both\", \"main\": \"index.js\", \"scripts\": {\"install\": \"node-gyp rebuild\"}}",
        ),
        ("node_modules/both/index.js", "module.exports = 1\n"),
        ("node_modules/both/binding.gyp", "{}\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(matches!(&error, BuildError::ServerNativeAddon { package, check: "binding.gyp", .. } if package == "both"), "{error}");
}

#[tokio::test]
async fn a_value_import_of_a_schema_fails_and_a_type_import_passes() {
    let error = build_error(&fixture("fixture-server-imports-schema")).await;
    assert!(
        matches!(&error, BuildError::ServerImportsSchema { importer, import } if importer == "packages/notes/server/index.ts" && import == "../schema"),
        "{error}"
    );
    assert_eq!(error.code(), "server_imports_schema");

    let dir = app(&[
        ("packages/notes/schema.ts", "export default { notes: { title: 'MARKER_SCHEMA_VALUE' } }\nexport type Note = { title: string }\n"),
        (
            "packages/notes/server/index.ts",
            "import type { Note } from '../schema'\nexport const make = (title: string): Note => ({ title })\n",
        ),
    ]);
    let module = build(dir.path()).await;
    assert!(!module.code.contains("MARKER_SCHEMA_VALUE"), "{}", module.code);
    assert!(!sources(&module.map).iter().any(|s| s.ends_with("schema.ts")), "{:?}", sources(&module.map));

    // The builder module of the client is a schema module too.
    let dir = app_with_client(&[(
        "packages/notes/server/index.ts",
        "import { text } from '@ferrobase/client/schema'\nexport const field = text()\n",
    )]);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerImportsSchema { importer, import } if importer == "packages/notes/server/index.ts" && import == "@ferrobase/client/schema"),
        "{error}"
    );
}

#[tokio::test]
async fn a_missing_export_in_node_modules_is_an_error() {
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { value } from 'thirdparty'\nexport const v = value\n"),
        ("node_modules/thirdparty/package.json", "{\"name\": \"thirdparty\", \"type\": \"module\", \"main\": \"index.js\"}"),
        ("node_modules/thirdparty/index.js", "import { notThere } from './other.js'\nexport const value = typeof notThere\n"),
        ("node_modules/thirdparty/other.js", "export const here = 1\n"),
    ]);
    let error = build_error(dir.path()).await;
    let BuildError::ServerBundle(diagnostics) = &error else { panic!("{error}") };
    assert!(diagnostics.iter().any(|d| d.code == "missing_export" && d.message.contains("notThere")), "{diagnostics:?}");

    // An unresolved import in node_modules is an error too: no shim, no external.
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { value } from 'needs-more'\nexport const v = value\n"),
        ("node_modules/needs-more/package.json", "{\"name\": \"needs-more\", \"type\": \"module\", \"main\": \"index.js\"}"),
        ("node_modules/needs-more/index.js", "import helper from 'not-installed'\nexport const value = helper\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(matches!(&error, BuildError::ServerBundle(d) if d.iter().any(|d| d.message.contains("not-installed"))), "{error}");
}

#[tokio::test]
async fn the_filter_module_and_no_schema_module_are_in_the_bundle() {
    let dir = app_with_client(&[(
        "packages/notes/server/index.ts",
        "import { hooks } from 'ferrobase:server'\nimport { eq } from '@ferrobase/client/filter'\nexport const open = eq('done', false)\nhooks.before('notes/notes', 'create', () => {})\n",
    )]);
    let module = build(dir.path()).await;
    let sources = sources(&module.map);
    // `filter.ts` only exports again the public names of `filter-core.ts`, so the source map names the implementation.
    assert!(sources.iter().any(|s| s.ends_with("/src/filter-core.ts")), "{sources:?}");
    assert!(!sources.iter().any(|s| s.ends_with("schema.ts")), "{sources:?}");
    assert!(sources.iter().all(|s| !s.starts_with('/') && !s.starts_with("..")), "{sources:?}");
}

/// Spec 16.3: the server bundle of the example holds no code of the schema module (`@ferrobase/client/schema` or a
/// `schema.ts` of a package): the source map lists the server code and the filter module of the client, and no
/// `schema.ts`.
#[tokio::test]
async fn the_server_bundle_of_the_example_holds_no_code_of_the_schema_module() {
    let module = build(&repo().join("example")).await;
    let sources = sources(&module.map);
    assert!(sources.iter().any(|s| s == "packages/notes/server/index.ts"), "{sources:?}");
    assert!(sources.iter().any(|s| s == "packages/notes/server/ferrobase-fields.ts"), "the generated fields are bundled: {sources:?}");
    assert!(sources.iter().any(|s| s.ends_with("/src/filter-core.ts")), "the filter module is bundled: {sources:?}");
    assert!(!sources.iter().any(|s| s.ends_with("schema.ts")), "{sources:?}");
    assert!(!module.code.contains("defineSchema"), "the bundle holds code of the schema module");
}

#[tokio::test]
async fn the_read_rule_applies_to_server_code() {
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { key } from '../.private/key.js'\nexport const k = key\n"),
        ("packages/notes/.private/key.js", "export const key = 'MARKER_PRIVATE'\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(matches!(&error, BuildError::FileRefused { importer, .. } if importer == "packages/notes/server/index.ts"), "{error}");
}

// Fix round 1.

/// Nothing but `ferrobase:server` may stay an import of the module: the server has no network and loads no other
/// module. A URL that Rolldown makes external by itself, and every other way to an external import, fails.
#[tokio::test]
async fn an_import_that_would_stay_external_fails_with_its_chain() {
    let imports = ["https://cdn.example/x.js", "http://cdn.example/x.js", "//cdn.example/x.js"];
    for import in imports {
        let source = format!("import x from '{import}'\nexport const v = x\n");
        let dir = app(&[("packages/notes/server/index.ts", source.as_str())]);
        let error = build_error(dir.path()).await;
        assert!(
            matches!(&error, BuildError::ServerExternalImport { import: i, chain } if i == import && chain == &["packages/notes/server/index.ts"]),
            "{import}: {error}"
        );
        assert_eq!(error.code(), "server_external_import");
    }
    // The same from a package, and from a dynamic import.
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { y } from 'remote'\nexport const v = y\n"),
        ("node_modules/remote/package.json", "{\"name\": \"remote\", \"type\": \"module\", \"main\": \"index.js\"}"),
        ("node_modules/remote/index.js", "export const y = () => import('https://cdn.example/y.js')\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerExternalImport { import, chain }
            if import == "https://cdn.example/y.js" && chain == &["packages/notes/server/index.ts", "node_modules/remote/index.js"]),
        "{error}"
    );
    // `file:` does not resolve: an error of the bundle that names the import. An unknown `ferrobase:` module stays an
    // external import, so it is the error of an external import (the instance of a package is `ferrobase:server/<name>`).
    for (import, code) in [("file:///etc/hosts.js", "server_bundle_failed"), ("ferrobase:other", "server_external_import")] {
        let source = format!("import x from '{import}'\nexport const v = x\n");
        let dir = app(&[("packages/notes/server/index.ts", source.as_str())]);
        let error = build_error(dir.path()).await;
        assert_eq!(error.code(), code, "{import}: {error}");
        if code == "server_bundle_failed" {
            assert!(error.to_string().contains(&format!("Could not resolve '{import}' in packages/notes/server/index.ts")), "{error}");
        } else {
            assert!(
                matches!(&error, BuildError::ServerExternalImport { import: i, chain } if i == import && chain == &["packages/notes/server/index.ts"]),
                "{import}: {error}"
            );
            assert!(error.to_string().contains(import), "the message names the import: {error}");
        }
    }
}

/// A `data:` import is an error: Rolldown would bundle the text, and each import inside it would resolve with no
/// read rule, no schema check and no edge of the graph (a file anywhere on the machine, a schema module).
#[tokio::test]
async fn a_data_url_import_fails_with_its_chain() {
    let outside = ferrobase_testlog::private_tempdir();
    write(outside.path(), "creds.js", "export const secret = 'MARKER_OUTSIDE'\n");
    let secret = outside.path().join("creds.js");
    let imports = [
        "data:text/javascript,export default 1".to_string(),
        format!("data:text/javascript,export * from \"{}\"", secret.display()),
        "data:text/javascript,export * from \"@ferrobase/client/schema\"".to_string(),
        "data:application/json,{\"a\":1}".to_string(),
    ];
    for import in imports {
        let source = format!("import * as x from '{import}'\nexport const v = x\n");
        let dir = app_with_client(&[("packages/notes/server/index.ts", source.as_str())]);
        let error = build_error(dir.path()).await;
        assert!(
            matches!(&error, BuildError::ServerExternalImport { import: i, chain } if *i == import && chain == &["packages/notes/server/index.ts"]),
            "{import}: {error}"
        );
    }
    // From a package, too.
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { y } from 'inline'\nexport const v = y\n"),
        ("node_modules/inline/package.json", "{\"name\": \"inline\", \"type\": \"module\", \"main\": \"index.js\"}"),
        ("node_modules/inline/index.js", "export { default as y } from 'data:text/javascript,export default 2'\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerExternalImport { chain, .. } if chain == &["packages/notes/server/index.ts", "node_modules/inline/index.js"]),
        "{error}"
    );
}

/// An app whose server code imports the CommonJS package `cjs`, whose `index.js` is `text`; `dep` is a package that
/// resolves.
fn app_with_cjs(text: &str) -> tempfile::TempDir {
    app(&[
        ("packages/notes/server/index.ts", "import f from 'cjs'\nexport const v = f\n"),
        ("node_modules/cjs/package.json", "{\"name\": \"cjs\", \"main\": \"index.js\"}"),
        ("node_modules/cjs/index.js", text),
        ("node_modules/dep/package.json", "{\"name\": \"dep\", \"main\": \"index.js\"}"),
        ("node_modules/dep/index.js", "module.exports = { value: 1 }\n"),
    ])
}

/// The forms of `require` (QuickJS has no `require`). A `require` of a bundled module becomes a call of its wrapper.
/// Rolldown keeps `__require(…)` for a computed name and for a name that does not resolve inside a `try` block. The
/// unguarded call always throws: an error. The guarded one is an optional dependency: a warning.
#[tokio::test]
async fn each_form_of_require_that_stays_in_the_output_is_an_error_or_a_warning() {
    // (a) A static require of a module that resolves: bundled, no require remains.
    let dir = app_with_cjs("const dep = require('dep')\nmodule.exports = () => dep.value\n");
    let module = build(dir.path()).await;
    assert!(!module.code.contains("__require(") && module.code.contains("require_dep()"), "{}", module.code);
    assert!(module.warnings.is_empty(), "{:?}", module.warnings);

    // (b) The optional-dependency pattern: a warning that names the package, the call and the file.
    let dir = app_with_cjs("let opt = null\ntry { opt = require('optional-missing') } catch (e) {}\nmodule.exports = () => opt\n");
    let module = build(dir.path()).await;
    assert!(module.code.contains("__require(\"optional-missing\")"), "{}", module.code);
    let [warning] = module.warnings.as_slice() else { panic!("{:?}", module.warnings) };
    assert_eq!(warning.code, "server_optional_require");
    assert_eq!(warning.file.as_deref(), Some("node_modules/cjs/index.js"));
    assert!(
        warning.message.contains("the package cjs") && warning.message.contains("require(\"optional-missing\")"),
        "{}",
        warning.message
    );
    // A computed name inside a `try` block is the same pattern.
    let dir = app_with_cjs("module.exports = (name) => { try { return require(name) } catch (e) { return null } }\n");
    let module = build(dir.path()).await;
    assert!(module.warnings.iter().any(|w| w.code == "server_optional_require" && w.message.contains("computed")), "{:?}", module.warnings);

    // (c) A computed name with no `try` block: an error with the chain.
    let dir = app_with_cjs("module.exports = (name) => require(name)\n");
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerRequire { call, chain }
            if call == "require() of a computed value" && chain == &["packages/notes/server/index.ts", "node_modules/cjs/index.js"]),
        "{error}"
    );
    assert_eq!(error.code(), "server_require");
    // A `try` block around the function that calls it later guards nothing.
    let dir = app_with_cjs("try { module.exports = (name) => require(name) } catch (e) {}\n");
    let error = build_error(dir.path()).await;
    assert!(matches!(&error, BuildError::ServerRequire { .. }), "{error}");
    // A name that does not resolve, with no `try` block: Rolldown's own error.
    let dir = app_with_cjs("const opt = require('optional-missing')\nmodule.exports = () => opt\n");
    let error = build_error(dir.path()).await;
    assert!(error.to_string().contains("Could not resolve 'optional-missing'"), "{error}");
}

/// The app's own tsconfig is the only one (as for the web build): a `tsconfig.json` above the app does not change
/// the bytes, and the `paths` of the app's own tsconfig apply to server code, as `tsc` reads them.
#[tokio::test]
async fn a_tsconfig_above_the_app_does_not_change_the_bytes() {
    let source = "import { label } from '@lib/label'\nclass Note { title = 'x'; declare kind: string }\nexport const make = (): Note => new Note()\nexport const tag = label\n";
    let files = [
        ("packages/notes/server/index.ts", source),
        ("packages/notes/lib/label.ts", "export const label = 'MARKER_LABEL'\n"),
        ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"@lib/*": ["./packages/notes/lib/*"]}}}"#),
    ];
    let plain = ferrobase_testlog::private_tempdir();
    let with_parent = ferrobase_testlog::private_tempdir();
    for root in [plain.path(), with_parent.path()] {
        for (relative, text) in files {
            write(&root.join("app"), relative, text);
        }
    }
    write(
        with_parent.path(),
        "tsconfig.json",
        r#"{"compilerOptions": {"useDefineForClassFields": false, "experimentalDecorators": true, "jsx": "preserve", "baseUrl": ".", "paths": {"@lib/*": ["./elsewhere/*"]}}}"#,
    );
    let one = build(&plain.path().join("app")).await;
    let two = build(&with_parent.path().join("app")).await;
    assert_eq!(one.code, two.code);
    assert_eq!(one.map, two.map);
    assert!(one.code.contains("MARKER_LABEL"), "the app's own paths apply: {}", one.code);

    // An app with no tsconfig of its own: the one above it is not read either (Rolldown's default looks up the
    // directories for the nearest one).
    for root in [plain.path(), with_parent.path()] {
        std::fs::remove_file(root.join("app/tsconfig.json")).unwrap();
        write(
            &root.join("app"),
            "packages/notes/server/index.ts",
            "class Note { title = 'x'; declare kind: string }\nexport const make = (): Note => new Note()\n",
        );
    }
    let one = build(&plain.path().join("app")).await;
    let two = build(&with_parent.path().join("app")).await;
    assert_eq!(one.code, two.code);
}

/// An inline `type` keeps a bare import of the module (only `import type` is removed), so the schema module would
/// still run on the server: it is refused, and the message names the form that is allowed.
#[tokio::test]
async fn an_inline_type_import_of_a_schema_is_refused_with_the_form_that_passes() {
    let dir = app(&[
        ("packages/notes/schema.ts", "export default { notes: {} }\nexport type Note = { title: string }\n"),
        (
            "packages/notes/server/index.ts",
            "import { type Note } from '../schema'\nexport const make = (title: string): Note => ({ title })\n",
        ),
    ]);
    let error = build_error(dir.path()).await;
    assert!(matches!(&error, BuildError::ServerImportsSchema { .. }), "{error}");
    assert!(error.to_string().contains("import type { … }"), "{error}");
}

/// Only bundled code counts: a module of a package that tree-shaking drops may import a built-in; a module that is
/// in the bundle fails, and the error names its package.
#[tokio::test]
async fn a_builtin_counts_only_in_bundled_code() {
    let package = [
        ("node_modules/split/package.json", "{\"name\": \"split\", \"type\": \"module\", \"main\": \"index.js\", \"sideEffects\": false}"),
        ("node_modules/split/index.js", "export { pure } from './pure.js'\nexport { reads } from './reads.js'\n"),
        ("node_modules/split/pure.js", "export const pure = (text) => text.trim()\n"),
        ("node_modules/split/reads.js", "import { readFileSync } from 'node:fs'\nexport const reads = () => readFileSync('x')\n"),
    ];
    let mut files = vec![("packages/notes/server/index.ts", "import { pure } from 'split'\nexport const p = pure\n")];
    files.extend(package);
    let dir = app(&files);
    let module = build(dir.path()).await;
    assert!(module.code.contains("text.trim()") && !module.code.contains("node:fs"), "{}", module.code);

    let mut files = vec![("packages/notes/server/index.ts", "import { reads } from 'split'\nexport const r = reads\n")];
    files.extend(package);
    let dir = app(&files);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerNodeBuiltin { module, package: Some(p), chain }
            if module == "node:fs" && p == "split" && chain.last().map(String::as_str) == Some("node_modules/split/reads.js")),
        "{error}"
    );
}

/// Check 2 follows a link only when its real target is inside the package. A link that leaves the package (here to
/// a directory with an unrelated `.node` file) is not followed and is no error. A link back to a directory above it
/// ends that branch.
#[tokio::test]
async fn the_addon_file_check_follows_only_links_inside_the_package() {
    let outside = ferrobase_testlog::private_tempdir();
    write(outside.path(), "darwin-arm64/addon.node", "not a real addon\n");
    let dir = app(&[
        ("packages/notes/server/index.ts", "import value from 'linked-prebuilds'\nexport const v = value\n"),
        ("node_modules/linked-prebuilds/package.json", "{\"name\": \"linked-prebuilds\", \"main\": \"index.js\"}"),
        ("node_modules/linked-prebuilds/index.js", "module.exports = 1\n"),
    ]);
    let root = dir.path().join("node_modules/linked-prebuilds");
    std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("prebuilds")).unwrap();
    let module = build(dir.path()).await;
    assert!(module.warnings.is_empty(), "{:?}", module.warnings);

    // A link inside the package to a directory of the package that holds an addon file: found.
    write(&root, "vendor/darwin-arm64/addon.node", "not a real addon\n");
    std::os::unix::fs::symlink(root.join("vendor"), root.join("build")).unwrap();
    let error = build_error(dir.path()).await;
    assert!(matches!(&error, BuildError::ServerNativeAddon { package, check: "file", .. } if package == "linked-prebuilds"), "{error}");
}

#[tokio::test]
async fn node_env_is_production_and_each_form_of_a_builtin_import_fails() {
    let dir = app(&[("packages/notes/server/index.ts", "export const mode = process.env.NODE_ENV\n")]);
    let module = build(dir.path()).await;
    assert!(module.code.contains("\"production\"") && !module.code.contains("process.env"), "{}", module.code);

    for (source, expected) in [
        ("export const load = () => import('node:fs')\n", "node:fs"),
        ("import { ReadableStream } from 'node:stream/web'\nexport const s = ReadableStream\n", "node:stream/web"),
        ("import { ReadableStream } from 'stream/web'\nexport const s = ReadableStream\n", "stream/web"),
    ] {
        let dir = app(&[("packages/notes/server/index.ts", source)]);
        let error = build_error(dir.path()).await;
        assert!(
            matches!(&error, BuildError::ServerNodeBuiltin { module, package: None, chain } if module == expected && chain == &["packages/notes/server/index.ts"]),
            "{expected}: {error}"
        );
    }
}

const STEP_FILE: &str = "packages/notes/migrations/0002_titles.data.ts";

/// A data step with the text `step`, and a server module that registers a job.
fn app_with_a_data_step(step: &str) -> tempfile::TempDir {
    app(&[
        ("packages/notes/server/index.ts", "import { jobs } from 'ferrobase:server'\njobs.define('digest', () => {})\n"),
        ("packages/notes/migrations/0002_titles.sql", "-- ferrobase migration, format 1\n-- up\nSELECT 1;\n"),
        (STEP_FILE, step),
    ])
}

/// A data step is a part of the bundle (ruling 2): the generated entry loads `server/index.ts` first, then each data step
/// in package and file order, and registers it with the hidden function of `ferrobase:server` under
/// `<package>/<file stem>`. The source map names the data step.
#[tokio::test]
async fn a_data_step_is_a_part_of_the_bundle_and_registers_after_the_server_module() {
    let step =
        "import type { DataStep } from 'ferrobase:server'\nexport default { up() { return 'MARK_UP' }, down() {} } satisfies DataStep\n";
    let dir = app_with_a_data_step(step);
    write(dir.path(), "packages/notes/migrations/0001_a.data.ts", "export default { up() { return 'MARK_ALPHA' } }\n");
    let module = build(dir.path()).await;
    let code = &module.code;
    for needle in ["__registerMigrationStep", "notes/0002_titles", "notes/0001_a", "MARK_UP", "MARK_ALPHA"] {
        assert!(code.contains(needle), "missing {needle:?}:\n{code}");
    }
    let at = |needle: &str| code.find(needle).unwrap_or_else(|| panic!("no {needle:?}:\n{code}"));
    assert!(
        at("jobs.define") < at("MARK_ALPHA") && at("MARK_ALPHA") < at("MARK_UP"),
        "the server module, then each step in package order:\n{code}"
    );
    let named = sources(&module.map);
    assert!(named.iter().any(|s| s == STEP_FILE), "{named:?}");
    assert!(!code.contains(": DataStep"), "the types are removed");

    // An app with no `server/index.ts` bundles its data steps too.
    let dir = app(&[(STEP_FILE, step)]);
    let module = build(dir.path()).await;
    assert!(module.code.contains("notes/0002_titles"), "{}", module.code);
}

/// An app with no data step has the bundle that it had before: no hidden function, no entry of ours.
#[tokio::test]
async fn an_app_with_no_data_step_has_no_registration_of_one() {
    let dir = app(&[("packages/notes/server/index.ts", "import { jobs } from 'ferrobase:server'\njobs.define('digest', () => {})\n")]);
    let module = build(dir.path()).await;
    assert!(!module.code.contains("__registerMigrationStep"), "{}", module.code);
}

/// D7: the default export of a data step must have a function `up`; the build says which file and why.
#[tokio::test]
async fn a_data_step_with_no_up_fails_the_build_with_migration_step_shape() {
    for step in [
        "export default {}\n",
        "export default { down() {} }\n",
        "export default { up: 5 }\n",
        "export default { down() {} } satisfies object\n",
        "const step = { down() {} }\nexport default step\n",
        "export default 'text'\n",
        "export const up = () => {}\n",
    ] {
        let dir = app_with_a_data_step(step);
        let error = build_error(dir.path()).await;
        assert_eq!(error.code(), "migration_step_shape", "{step}: {error}");
        let text = error.to_string();
        assert!(text.contains(STEP_FILE) && text.contains("`up`"), "{step}: {text}");
    }
    // A form that the build cannot judge before it runs (a call, an import) passes: the load checks it.
    for step in ["import step from './other'\nexport default step\n", "const make = () => ({ up() {} })\nexport default make()\n"] {
        let dir = app_with_a_data_step(step);
        write(dir.path(), "packages/notes/migrations/other.ts", "export default { up() {} }\n");
        build(dir.path()).await;
    }
}

/// A data step whose name is not `NNNN_<name>.data.ts` fails the build (the start would fail with `BadName`).
#[tokio::test]
async fn a_misnamed_data_step_fails_the_build() {
    for name in ["titles.data.ts", "002_titles.data.ts", "0002-titles.data.ts", "0002_Titles.data.ts", "0002_.data.ts"] {
        let dir = app(&[(&format!("packages/notes/migrations/{name}"), "export default { up() {} }\n")]);
        let error = build_error(dir.path()).await;
        assert_eq!(error.code(), "migration_step_shape", "{name}: {error}");
        assert!(error.to_string().contains(name), "{name}: {error}");
    }
}

/// A data step may import files and npm modules as server code does, and not the value of a schema.
#[tokio::test]
async fn a_data_step_follows_the_rules_of_server_imports() {
    let dir = app_with_client(&[
        ("packages/notes/schema.ts", "export default {}\n"),
        (STEP_FILE, "import schema from '../schema'\nexport default { up() { return schema } }\n"),
    ]);
    let error = build_error(dir.path()).await;
    assert!(
        matches!(&error, BuildError::ServerImportsSchema { importer, import } if importer == STEP_FILE && import == "../schema"),
        "{error}"
    );

    let dir = app(&[(STEP_FILE, "import { readFileSync } from 'node:fs'\nexport default { up() { return readFileSync } }\n")]);
    let error = build_error(dir.path()).await;
    assert_eq!(error.code(), "server_node_builtin", "{error}");
}

/// The text that the field module must have in the tests of `server_fields_stale`.
const FIELDS: &str = "export const fields = { MARK_FIELDS: 1 }\n";

/// The `--app` text that the tests of `server_fields_stale` give: a space and a quote, so the message must quote it.
const APP_ARGUMENT: &str = "my app's dir";

/// `build_one_with` and the expected text `FIELDS`.
async fn build_with_fields(app: &Path) -> Result<One, BuildError> {
    build_one_with(app, FIELDS, APP_ARGUMENT).await
}

/// Each form of an import of `server/ferrobase-fields.ts`: the files of the app (with `server/ferrobase-fields.ts`
/// left out) and a name.
fn fields_importers() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    let tsconfig = ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"@server/*": ["./packages/notes/server/*"]}}}"#);
    vec![
        (
            "no extension",
            vec![("packages/notes/server/index.ts", "import { fields } from './ferrobase-fields'\nexport const f = fields\n")],
        ),
        (
            "the .ts extension",
            vec![("packages/notes/server/index.ts", "import { fields } from './ferrobase-fields.ts'\nexport const f = fields\n")],
        ),
        (
            "the .js extension",
            vec![("packages/notes/server/index.ts", "import { fields } from './ferrobase-fields.js'\nexport const f = fields\n")],
        ),
        (
            "a file in a subdirectory",
            vec![
                ("packages/notes/server/index.ts", "export { f } from './lib/use'\n"),
                ("packages/notes/server/lib/use.ts", "import { fields } from '../ferrobase-fields'\nexport const f = fields\n"),
            ],
        ),
        ("an import()", vec![("packages/notes/server/index.ts", "export const load = () => import('./ferrobase-fields')\n")]),
        ("a re-export", vec![("packages/notes/server/index.ts", "export * from './ferrobase-fields'\n")]),
        (
            "a tsconfig alias",
            vec![
                tsconfig,
                ("packages/notes/server/index.ts", "import { fields } from '@server/ferrobase-fields'\nexport const f = fields\n"),
            ],
        ),
    ]
}

#[tokio::test]
async fn a_stale_fields_module_that_server_code_imports_fails_and_names_the_command() {
    let importers = fields_importers();
    assert!(!importers.is_empty());
    for (form, files) in importers {
        // The same text: the build passes and bundles it.
        let dir = app(&files);
        write(dir.path(), "packages/notes/server/ferrobase-fields.ts", FIELDS);
        let module = build_with_fields(dir.path()).await.unwrap_or_else(|e| panic!("{form}: {e}"));
        assert!(module.code.contains("MARK_FIELDS"), "{form}: {}", module.code);

        // CRLF line ends (a checkout with `core.autocrlf=true`): the same text.
        write(dir.path(), "packages/notes/server/ferrobase-fields.ts", &FIELDS.replace('\n', "\r\n"));
        build_with_fields(dir.path()).await.unwrap_or_else(|e| panic!("{form}: CRLF is current: {e}"));

        // Another text, also with CRLF, and a lone CR (not a line end that a checkout makes): `differs`.
        for stale in [
            "export const fields = { MARK_FIELDS: 2 }\n",
            "export const fields = { MARK_FIELDS: 2 }\r\n",
            "export const fields = { MARK_FIELDS: 1 }\r",
        ] {
            write(dir.path(), "packages/notes/server/ferrobase-fields.ts", stale);
            let error = build_with_fields(dir.path()).await.err().unwrap_or_else(|| panic!("{form}: {stale:?} must fail"));
            assert!(
                matches!(&error, BuildError::ServerFieldsStale { reason: "differs", app, .. } if app == APP_ARGUMENT),
                "{form}: {error}"
            );
            assert_eq!(error.code(), "server_fields_stale");
            let message = error.to_string();
            assert!(message.contains(r"ferrobase types --app 'my app'\''s dir'") && message.contains("differs"), "{form}: {message}");
            let diagnostics = error.diagnostics();
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0].file.as_deref(), Some("packages/notes/server/ferrobase-fields.ts"), "{form}");
        }

        // No file: `absent`, not the unresolved import of Rolldown. Only the relative forms can say it: an alias names
        // no file that does not exist.
        if form != "a tsconfig alias" {
            std::fs::remove_file(dir.path().join("packages/notes/server/ferrobase-fields.ts")).unwrap();
            let error = build_with_fields(dir.path()).await.err().unwrap_or_else(|| panic!("{form}: absent must fail"));
            assert!(matches!(error, BuildError::ServerFieldsStale { reason: "absent", .. }), "{form}: {error}");
            assert!(error.to_string().contains("is absent"), "{form}: {error}");
        }
    }
}

#[tokio::test]
async fn a_stale_fields_module_that_no_code_imports_or_only_a_type_import_names_passes() {
    for index in [
        "export const one = 1\n",
        "import type { fields } from './ferrobase-fields'\nexport type F = typeof fields\nexport const one = 1\n",
        // A file of that name in another directory is not the module.
        "import { fields } from './lib/ferrobase-fields'\nexport const f = fields\n",
    ] {
        let dir = app(&[
            ("packages/notes/server/index.ts", index),
            ("packages/notes/server/lib/ferrobase-fields.ts", "export const fields = 1\n"),
            ("packages/notes/server/ferrobase-fields.ts", "export const fields = { STALE: 1 }\n"),
        ]);
        let module = build_with_fields(dir.path()).await.unwrap_or_else(|e| panic!("{index}: {e}"));
        assert!(!module.code.contains("STALE"), "{}", module.code);
    }
}

#[tokio::test]
async fn with_no_expected_text_the_fields_module_is_not_checked() {
    let dir = app(&[
        ("packages/notes/server/index.ts", "import { fields } from './ferrobase-fields'\nexport const f = fields\n"),
        ("packages/notes/server/ferrobase-fields.ts", "export const fields = { OTHER: 1 }\n"),
    ]);
    let module = build(dir.path()).await;
    assert!(module.code.contains("OTHER"), "{}", module.code);
}

#[test]
fn the_text_compare_takes_crlf_as_lf_and_nothing_else() {
    use ferrobase_build::same_generated_text;
    assert!(same_generated_text(b"a\nb\n", "a\nb\n"));
    assert!(same_generated_text(b"a\r\nb\r\n", "a\nb\n"));
    assert!(same_generated_text(b"a\r\nb\n", "a\nb\n"));
    assert!(!same_generated_text(b"a\rb\n", "a\nb\n"));
    assert!(!same_generated_text(b"a\r\r\nb\n", "a\nb\n"));
    assert!(!same_generated_text(b"a\nb", "a\nb\n"));
    assert!(!same_generated_text(b"a\nc\n", "a\nb\n"));
}

#[test]
fn a_shell_word_is_quoted_when_the_shell_would_change_it() {
    use ferrobase_build::shell_word;
    assert_eq!(shell_word("example"), "example");
    assert_eq!(shell_word("/tmp/app-1/x_y.z"), "/tmp/app-1/x_y.z");
    assert_eq!(shell_word("my app"), "'my app'");
    assert_eq!(shell_word("it's"), r"'it'\''s'");
    assert_eq!(shell_word("$HOME/a"), "'$HOME/a'");
    assert_eq!(shell_word(""), "''");
    // A control character is written as an escape, so the message never holds it.
    assert_eq!(shell_word("a\nb"), r"'a\u{a}b'");
    assert_eq!(shell_word("a\u{1b}[31m"), r"'a\u{1b}[31m'");
}
