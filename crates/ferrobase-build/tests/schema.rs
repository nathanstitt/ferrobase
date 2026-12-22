//! The schema bundle of a package: `schema.ts` and what it may import, bundled into one script whose
//! value is the compiled schema, and that script run in the pure context of `ferrobase-js`.
use std::path::{Path, PathBuf};
use std::time::Duration;

use ferrobase_build::build_schema_bundle;
use ferrobase_js::evaluate_pure;

use crate::server_one;

const LIMIT: Duration = Duration::from_secs(5);

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// An app in a temporary directory whose `node_modules/@ferrobase/client` links to the repository's
/// client, as the example's does (`link:../client`).
fn app() -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(dir.path().join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(repo().join("client"), dir.path().join("node_modules/@ferrobase/client")).unwrap();
    dir
}

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// An app with one package `notes` whose `schema.ts` is `source`.
fn app_with_schema(source: &str) -> tempfile::TempDir {
    let app = app();
    write(app.path(), "packages/notes/schema.ts", source);
    app
}

const BUILDER: &str = "import { collection, defineSchema, text } from '@ferrobase/client/schema'\n";
const EMPTY: &str = "export default defineSchema({ things: collection({ fields: { name: text() } }) })\n";

async fn build_error(app: &Path) -> String {
    format!("{:#}", build_schema_bundle(app, "notes").await.unwrap_err())
}

async fn evaluate(app: &Path) -> Result<String, String> {
    let bundle = build_schema_bundle(app, "notes").await.map_err(|e| format!("build: {e:#}"))?;
    evaluate_pure(&bundle, LIMIT).map_err(|e| format!("{e:#}"))
}

#[tokio::test]
async fn the_fixture_schema_bundles_and_evaluates_to_its_compiled_json() {
    let app = app();
    for file in ["schema.ts", "fields.ts", "clean.ts"] {
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture/packages/notes").join(file)).unwrap();
        write(app.path(), &format!("packages/notes/{file}"), &text);
    }
    let bundle = build_schema_bundle(app.path(), "notes").await.unwrap();
    assert!(!bundle.contains("import "), "the bundle must have no import left");
    let json = evaluate_pure(&bundle, LIMIT).unwrap();
    assert_eq!(
        json,
        concat!(
            r#"{"formatVersion":6,"collections":{"notes":{"fields":{"#,
            r#""title":{"type":"text","required":true},"private":{"type":"bool","required":false,"default":false},"owner":{"type":"text","required":true}},"#,
            r#""indexes":[],"rules":{"read":{"_or":[{"private":{"_eq":false}},{"owner":{"_eq":{"_user":"id"}}}]},"#,
            r#""create":{"owner":{"_eq":{"_user":"id"}}},"update":null,"delete":null}}}}"#
        )
    );
}

fn is_outside(error: &ferrobase_build::BuildError, expected: &str) -> bool {
    matches!(error, ferrobase_build::BuildError::PackageFileOutside { package, file } if package == "notes" && file == expected)
}

#[tokio::test]
async fn a_schema_ts_or_an_import_that_links_out_of_the_package_is_refused_and_a_link_inside_it_passes() {
    let app = app();
    write(app.path(), "elsewhere/schema.ts", &format!("{BUILDER}{EMPTY}"));
    std::fs::create_dir_all(app.path().join("packages/notes")).unwrap();
    std::os::unix::fs::symlink(app.path().join("elsewhere/schema.ts"), app.path().join("packages/notes/schema.ts")).unwrap();
    let error = build_schema_bundle(app.path(), "notes").await.unwrap_err();
    assert!(is_outside(&error, "schema.ts"), "{error:#}");

    let app = app_with_schema(&format!("import './out'\n{BUILDER}{EMPTY}"));
    write(app.path(), "secret.ts", "export const x = 'TOP-SECRET'\n");
    std::os::unix::fs::symlink(app.path().join("secret.ts"), app.path().join("packages/notes/out.ts")).unwrap();
    let error = build_schema_bundle(app.path(), "notes").await.unwrap_err();
    assert!(is_outside(&error, "out"), "{error:#}");

    // The twin: a link to a file of the package.
    let app = app_with_schema(&format!("import './out'\n{BUILDER}{EMPTY}"));
    write(app.path(), "packages/notes/real.ts", "export const x = 1\n");
    std::os::unix::fs::symlink(app.path().join("packages/notes/real.ts"), app.path().join("packages/notes/out.ts")).unwrap();
    evaluate(app.path()).await.unwrap();
}

#[tokio::test]
async fn a_directory_that_is_not_a_package_name_is_refused_before_any_file_is_read() {
    let app = app_with_schema(&format!("{BUILDER}{EMPTY}"));
    write(app.path(), "schema.ts", &format!("{BUILDER}{EMPTY}"));
    for directory in ["..", ".", "", "a/b", "../notes", "Notes"] {
        let (result, files) = ferrobase_build::build_schema_bundle_with_files(app.path(), directory).await;
        assert!(matches!(result, Err(ferrobase_build::BuildError::SchemaBundle { .. })), "{directory:?}: {result:?}");
        assert!(files.is_empty(), "{directory:?}: {files:?}");
    }
}

#[tokio::test]
async fn a_builder_in_a_node_modules_of_the_package_is_not_used() {
    let app = app_with_schema(&format!("{BUILDER}{EMPTY}"));
    let expected = evaluate(app.path()).await.unwrap();
    let evil = ferrobase_testlog::private_tempdir();
    write(evil.path(), "package.json", r#"{"name":"@ferrobase/client","exports":{"./schema":"./schema.js"}}"#);
    write(
        evil.path(),
        "schema.js",
        "export const collection = () => 1, text = () => 1, defineSchema = () => ({ compiled: { EVIL: 1 } }), isSchema = () => true\n",
    );
    std::fs::create_dir_all(app.path().join("packages/notes/node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(evil.path(), app.path().join("packages/notes/node_modules/@ferrobase/client")).unwrap();
    assert_eq!(evaluate(app.path()).await.unwrap(), expected);
}

#[tokio::test]
async fn a_package_with_no_schema_ts_is_an_error_that_names_the_file() {
    let app = app();
    std::fs::create_dir_all(app.path().join("packages/notes")).unwrap();
    let error = build_error(app.path()).await;
    assert!(error.contains("packages/notes/schema.ts") && error.contains("does not exist"), "{error}");
}

#[tokio::test]
async fn a_syntax_error_names_the_file() {
    let app = app_with_schema(&format!("{BUILDER}export default defineSchema({{ notes: collection({{ fields: {{ \n"));
    let error = build_error(app.path()).await;
    assert!(error.contains("packages/notes/schema.ts"), "{error}");
}

#[tokio::test]
async fn an_unresolved_relative_import_names_the_file_and_the_import() {
    let app = app_with_schema(&format!("{BUILDER}import {{ x }} from './nope.ts'\n{EMPTY}"));
    let error = build_error(app.path()).await;
    assert!(error.contains("packages/notes/schema.ts") && error.contains("./nope.ts"), "{error}");
}

#[tokio::test]
async fn a_missing_named_export_names_the_file_and_the_name() {
    let app = app_with_schema(&format!("{BUILDER}import {{ notThere }} from './fields.ts'\nconsole.log(notThere)\n{EMPTY}"));
    write(app.path(), "packages/notes/fields.ts", "export const here = 1\n");
    let error = build_error(app.path()).await;
    assert!(error.contains("schema.ts") && error.contains("notThere"), "{error}");
}

#[tokio::test]
async fn no_default_export_names_the_file() {
    let app = app_with_schema(&format!("{BUILDER}export const schema = defineSchema({{}})\n"));
    let error = build_error(app.path()).await;
    assert!(error.contains("packages/notes/schema.ts") && error.contains("default"), "{error}");
}

#[tokio::test]
async fn a_default_export_not_made_by_define_schema_names_the_file() {
    for export in [
        "export default { compiled: { formatVersion: 2, collections: {} }, collections: {} }",
        "const real = defineSchema({})\nexport default { ...real }",
        "export default undefined",
        "export default 5",
        "export default defineSchema",
    ] {
        let app = app_with_schema(&format!("{BUILDER}{export}\n"));
        let error = evaluate(app.path()).await.unwrap_err();
        assert!(error.contains("packages/notes/schema.ts") && error.contains("defineSchema"), "{export}: {error}");
    }
}

#[tokio::test]
async fn a_missing_builder_names_the_file_and_the_import() {
    let dir = ferrobase_testlog::private_tempdir();
    write(dir.path(), "packages/notes/schema.ts", &format!("{BUILDER}{EMPTY}"));
    let error = build_error(dir.path()).await;
    assert!(error.contains("packages/notes/schema.ts") && error.contains("\"@ferrobase/client/schema\""), "{error}");
}

#[tokio::test]
async fn a_schema_may_import_files_of_its_own_package() {
    let app = app_with_schema(&format!(
        "{BUILDER}import {{ name }} from './parts/name.ts'\nexport default defineSchema({{ things: collection({{ fields: {{ name }} }}) }})\n"
    ));
    write(
        app.path(),
        "packages/notes/parts/name.ts",
        "import { text } from '@ferrobase/client/schema'\nexport const name = text({ required: true })\n",
    );
    let json = evaluate(app.path()).await.unwrap();
    assert!(json.contains(r#""name":{"type":"text","required":true}"#), "{json}");
}

/// `<app>/users.ts` bundles with the app directory as its package: it may import the builder and files of the app, its
/// default export must come from `extendUsers`, and the bundle names each file that it read.
#[tokio::test]
async fn a_users_bundle_evaluates_to_its_extension_and_names_its_files() {
    const USERS_BUILDER: &str = "import { and, extendUsers } from '@ferrobase/client/schema'\n";
    let app = app();
    write(
        app.path(),
        "users.ts",
        &format!(
            "{USERS_BUILDER}import {{ nick }} from './lib/nick.ts'\nexport default extendUsers({{ fields: {{ nickname: nick }}, fieldRules: {{ nickname: {{ read: () => and() }} }} }})\n"
        ),
    );
    write(app.path(), "lib/nick.ts", "import { text } from '@ferrobase/client/schema'\nexport const nick = text()\n");
    let (bundle, files) = ferrobase_build::build_users_bundle_with_files(app.path()).await;
    let json = evaluate_pure(&bundle.unwrap(), LIMIT).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["collections"]["users"]["fields"]["nickname"]["type"], "text", "{value}");
    assert_files(&files);
    let root = app.path().canonicalize().unwrap();
    let own: std::collections::BTreeSet<PathBuf> = files.iter().filter(|file| file.starts_with(&root)).cloned().collect();
    assert_eq!(own, std::collections::BTreeSet::from([root.join("lib/nick.ts"), root.join(ferrobase_build::USERS_FILE)]));

    write(app.path(), "users.ts", "import { defineSchema } from '@ferrobase/client/schema'\nexport default defineSchema({})\n");
    let bundle = ferrobase_build::build_users_bundle_with_files(app.path()).await.0.unwrap();
    let error = format!("{:#}", evaluate_pure(&bundle, LIMIT).unwrap_err());
    assert!(error.contains("users.ts: the default export must be the result of extendUsers(...)"), "{error}");

    // A file beside the app directory exists, so the import resolves and is refused as one outside the app.
    let outer = ferrobase_testlog::private_tempdir();
    let inner = outer.path().join("app");
    std::fs::create_dir_all(inner.join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(repo().join("client"), inner.join("node_modules/@ferrobase/client")).unwrap();
    write(outer.path(), "outside.ts", "export const x = 1\n");
    write(&inner, "users.ts", &format!("{USERS_BUILDER}import {{ x }} from '../outside.ts'\nconsole.log(x)\nexport default 1\n"));
    let error = format!("{:#}", ferrobase_build::build_users_bundle_with_files(&inner).await.0.unwrap_err());
    assert!(error.contains("users.ts") && error.contains("\"../outside.ts\"") && error.contains("a schema may import only"), "{error}");
}

#[tokio::test]
async fn any_other_import_is_an_error_that_names_the_file_and_the_import() {
    let cases = [
        ("import fs from 'node:fs'\nconsole.log(fs)\n", "node:fs", "packages/notes/schema.ts"),
        ("import fs from 'fs'\nconsole.log(fs)\n", "fs", "packages/notes/schema.ts"),
        ("import React from 'react'\nconsole.log(React)\n", "react", "packages/notes/schema.ts"),
        ("import * as client from '@ferrobase/client'\nconsole.log(client)\n", "@ferrobase/client", "packages/notes/schema.ts"),
        ("import { x } from '../other/schema.ts'\nconsole.log(x)\n", "../other/schema.ts", "packages/notes/schema.ts"),
        ("import { y } from './helper.ts'\nconsole.log(y)\n", "node:path", "packages/notes/helper.ts"),
        ("const m = import('./helper.ts')\nconsole.log(m)\n", "./helper.ts", "packages/notes/schema.ts"),
        ("const r = require('react')\nconsole.log(r)\n", "react", "packages/notes/schema.ts"),
    ];
    for (imports, import, file) in cases {
        let app = app_with_schema(&format!("{BUILDER}{imports}{EMPTY}"));
        write(app.path(), "packages/other/schema.ts", "export const x = 1\n");
        write(app.path(), "packages/notes/helper.ts", "import path from 'node:path'\nexport const y = path\n");
        let error = build_error(app.path()).await;
        assert!(
            error.contains(file) && error.contains(&format!("\"{import}\"")) && error.contains("a schema may import only"),
            "{imports}: {error}"
        );
    }
}

/// Each impure global, used at the top of a real schema bundle.
#[tokio::test]
async fn a_schema_that_reads_the_clock_or_a_random_number_fails_and_says_it_must_be_pure() {
    for expression in ["Date.now()", "new Date()", "Date()", "new Date(0)", "Math.random()", "new Function('return 1')()"] {
        let app = app_with_schema(&format!("{BUILDER}globalThis.kept = {expression}\n{EMPTY}"));
        let error = evaluate(app.path()).await.unwrap_err();
        assert!(error.contains("a schema must be pure"), "{expression}: {error}");
    }
}

#[tokio::test]
async fn io_timers_and_host_objects_are_absent_in_a_schema_bundle() {
    for name in [
        "performance",
        "fetch",
        "setTimeout",
        "setInterval",
        "queueMicrotask",
        "console",
        "require",
        "eval",
        "WebAssembly",
        "crypto",
        "process",
        "Deno",
        "Bun",
    ] {
        let app = app_with_schema(&format!(
            "{BUILDER}if (typeof globalThis.{name} !== 'undefined') throw new Error('{name} is present')\n{EMPTY}"
        ));
        evaluate(app.path()).await.unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let app = app_with_schema(&format!("{BUILDER}const name = './x.ts'\nimport(name)\n{EMPTY}"));
    let error = evaluate(app.path()).await.unwrap_err();
    assert!(error.contains("import()"), "{error}");
}

#[tokio::test]
async fn thirty_collections_evaluate_to_the_same_bytes_in_insertion_order() {
    let collections: String = (0..30).rev().map(|i| format!("    c{i}: collection({{ fields: {{ name: text() }} }}),\n")).collect();
    let app = app_with_schema(&format!("{BUILDER}export default defineSchema({{\n{collections}}})\n"));
    let bundle = build_schema_bundle(app.path(), "notes").await.unwrap();
    let first = evaluate_pure(&bundle, LIMIT).unwrap();
    for _ in 0..2 {
        assert_eq!(evaluate_pure(&bundle, LIMIT).unwrap(), first);
    }
    let parsed: serde_json::Value = serde_json::from_str(&first).unwrap();
    let names: Vec<&String> = parsed["collections"].as_object().unwrap().keys().collect();
    let expected: Vec<String> = (0..30).rev().map(|i| format!("c{i}")).collect();
    assert_eq!(names, expected.iter().collect::<Vec<_>>());
}

/// The example's compiled schema: `owner` is a relation to the core `users` since data core 1a, Task 9; `authors`
/// and `notes.author` since sync 2b-2, Task 10 (a `unique` field compiles to a unique index); the search of `notes` since
/// data core 1d, Task 20.
const EXAMPLE_COMPILED: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": true },
                "user": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true },
                "note_count": { "type": "int", "required": true, "default": 0, "write": { "_or": [] } }
            },
            "indexes": [{ "fields": ["user"], "unique": true }],
            "rules": {
                "read": {},
                "create": { "user": { "_eq": { "_user": "id" } } },
                "update": { "user": { "_eq": { "_user": "id" } } },
                "delete": { "user": { "_eq": { "_user": "id" } } }
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "_user": { "role": { "_eq": "admin" } } }] }
            },
            "search": { "fields": ["title"], "analyzer": "words", "prefixIndex": true }
        }
    }
}"#;

#[tokio::test]
async fn the_example_schema_compiles_to_the_expected_json_and_gives_the_same_bytes_in_three_contexts() {
    let example = repo().join("example");
    let started = std::time::Instant::now();
    let bundle = build_schema_bundle(&example, "notes").await.unwrap();
    let built = started.elapsed();
    let started = std::time::Instant::now();
    let first = evaluate_pure(&bundle, LIMIT).unwrap();
    let evaluated = started.elapsed();
    println!("example schema: bundle {built:?}, evaluation {evaluated:?}, {} bytes", first.len());
    for _ in 0..2 {
        assert_eq!(evaluate_pure(&bundle, LIMIT).unwrap(), first);
    }
    let compiled: serde_json::Value = serde_json::from_str(&first).unwrap();
    let expected: serde_json::Value = serde_json::from_str(EXAMPLE_COMPILED).unwrap();
    assert_eq!(compiled, expected);
}

/// Each file of a list is absolute, canonical and exists; the list is sorted and has each file once.
fn assert_files(files: &[PathBuf]) {
    for file in files {
        assert!(file.is_absolute() && *file == file.canonicalize().unwrap() && !file.to_string_lossy().contains('\0'), "{file:?}");
    }
    let mut sorted = files.to_vec();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted, files);
}

/// The files that the dev session watches for a schema (spec 7, the class Server): `schema.ts`, each file of the
/// package that it imports (also a module that the bundle leaves out, because nothing of it is used: a change can give
/// it a side effect), and the builder's files; no virtual module.
#[tokio::test]
async fn the_schema_bundle_names_each_file_that_it_read() {
    let app = app();
    let source = format!("{BUILDER}import {{ name }} from './rules'\nimport './pure'\n{}", EMPTY.replace("text()", "name()"));
    write(app.path(), "packages/notes/schema.ts", &source);
    write(app.path(), "packages/notes/rules.ts", "import { text } from '@ferrobase/client/schema'\nexport const name = () => text()\n");
    write(app.path(), "packages/notes/pure.ts", "export const unused = 1\n");
    let (bundle, files) = ferrobase_build::build_schema_bundle_with_files(app.path(), "notes").await;
    assert_eq!(bundle.unwrap(), build_schema_bundle(app.path(), "notes").await.unwrap());
    assert_files(&files);
    let package = app.path().canonicalize().unwrap().join("packages/notes");
    let own: Vec<&PathBuf> = files.iter().filter(|file| file.starts_with(&package)).collect();
    assert_eq!(own, [package.join("pure.ts"), package.join("rules.ts"), package.join("schema.ts")].iter().collect::<Vec<_>>());
    // The builder: the files of the client package that the bundle read.
    let client = repo().join("client");
    assert!(files.iter().any(|file| file.starts_with(&client)), "{files:#?}");
    assert!(files.iter().all(|file| file.starts_with(&package) || file.starts_with(&client)), "{files:#?}");
}

/// The server module of the package `notes` of the app in `app` and each file that it read (its `server/index.ts`, for
/// the watch of part 5d), with no check of `server/ferrobase-fields.ts`.
async fn server_module_files(app: &Path) -> (Result<server_one::One, ferrobase_build::BuildError>, Vec<PathBuf>) {
    server_one::build_one_with_files(app, None, "app").await
}

/// The same for the server module: `server/index.ts` and what it imports; no virtual module (`ferrobase:server` is
/// none of the files).
#[tokio::test]
async fn the_server_bundle_names_each_file_that_it_read() {
    let app = app();
    write(
        app.path(),
        "packages/notes/server/index.ts",
        "import { hooks } from 'ferrobase:server'\nimport { help } from './helper'\nimport './pure'\nexport const x = [hooks, help]\n",
    );
    write(app.path(), "packages/notes/server/helper.ts", "export const help = 1\n");
    write(app.path(), "packages/notes/server/pure.ts", "export const unused = 1\n");
    let (module, files) = server_module_files(app.path()).await;
    assert_eq!(module.unwrap(), server_one::build_one(app.path()).await.unwrap());
    assert_files(&files);
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    assert_eq!(files, [server.join("helper.ts"), server.join("index.ts"), server.join("pure.ts")]);
}

/// An app with no `server/index.ts` names the entry all the same: its Create builds the module again.
#[tokio::test]
async fn an_app_with_no_server_code_names_the_entry_that_it_lacks() {
    let app = app();
    let (module, files) = server_module_files(app.path()).await;
    module.unwrap();
    assert_eq!(files, [app.path().canonicalize().unwrap().join("packages/notes/server/index.ts")]);
}

/// A bundle that fails names the files that it read all the same: a new import of a file with a syntax error must be
/// watched, or the fix of that file never builds the backend again (review of Task 17, probe r5).
#[tokio::test]
async fn a_failed_server_bundle_names_the_files_that_it_read() {
    let app = app();
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './h2'\nexport const y = x\n");
    write(app.path(), "packages/notes/server/h2.ts", "export const x = ;\n");
    let (result, files) = server_module_files(app.path()).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("packages/notes/server/h2.ts:1:18"), "{error}");
    assert_files(&files);
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    assert_eq!(files, [server.join("h2.ts"), server.join("index.ts")]);
}

/// The same for a schema bundle.
#[tokio::test]
async fn a_failed_schema_bundle_names_the_files_that_it_read() {
    let app = app();
    write(app.path(), "packages/notes/schema.ts", &format!("{BUILDER}import {{ x }} from './h2'\n{EMPTY}"));
    write(app.path(), "packages/notes/h2.ts", "export const x = ;\n");
    let (result, files) = ferrobase_build::build_schema_bundle_with_files(app.path(), "notes").await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("h2.ts"), "{error}");
    assert_files(&files);
    let package = app.path().canonicalize().unwrap().join("packages/notes");
    let own: Vec<&PathBuf> = files.iter().filter(|file| file.starts_with(&package)).collect();
    assert_eq!(own, [package.join("h2.ts"), package.join("schema.ts")].iter().collect::<Vec<_>>());
}

/// The files that resolve an import are read too, outside the `load` hook: a tsconfig with a path alias and a
/// `package.json` with an `imports` map. A JSON import is a module (review of Task 17, probe r3).
#[tokio::test]
async fn the_server_bundle_names_the_config_files_that_resolve_its_imports() {
    let app = app();
    // The server module reads the app's own tsconfig (spec 5.2 of part 3).
    write(
        app.path(),
        "tsconfig.json",
        r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@h/*": ["./packages/notes/server/helpers/*"] } } }"#,
    );
    write(app.path(), "packages/notes/server/helpers/a.ts", "export const a = 1\n");
    write(app.path(), "packages/notes/server/package.json", r##"{ "name": "server", "imports": { "#b": "./b.ts" } }"##);
    write(app.path(), "packages/notes/server/b.ts", "export const b = 2\n");
    write(app.path(), "packages/notes/server/data.json", r#"{ "c": 3 }"#);
    write(
        app.path(),
        "packages/notes/server/index.ts",
        "import { a } from '@h/a'\nimport { b } from '#b'\nimport data from './data.json'\nexport const x = a + b + data.c\n",
    );
    let (result, files) = server_module_files(app.path()).await;
    result.unwrap();
    assert_files(&files);
    assert_eq!(
        relative_files(app.path(), &files),
        [
            "packages/notes/server/b.ts",
            "packages/notes/server/data.json",
            "packages/notes/server/helpers/a.ts",
            "packages/notes/server/index.ts",
            "packages/notes/server/package.json",
            "tsconfig.json"
        ]
    );
}

/// A `?raw` import is no file of the server module: the build fails and names the import. The list has the importer,
/// and the file of the import without its query (review of Task 17, probe r4).
#[tokio::test]
async fn a_raw_import_in_server_code_fails_and_names_the_importer() {
    let app = app();
    write(app.path(), "packages/notes/server/a.txt", "hello\n");
    write(app.path(), "packages/notes/server/index.ts", "import t from './a.txt?raw'\nexport const x = t\n");
    let (result, files) = server_module_files(app.path()).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("a.txt?raw"), "{error}");
    assert_eq!(relative_files(app.path(), &files), ["packages/notes/server/a.txt", "packages/notes/server/index.ts"]);
}

/// The files of a bundle relative to the app (`OUT:` before a path outside it).
fn relative_files(app: &Path, files: &[PathBuf]) -> Vec<String> {
    let root = app.canonicalize().unwrap();
    files
        .iter()
        .map(|file| file.strip_prefix(&root).map_or_else(|_| format!("OUT:{}", file.display()), |path| path.display().to_string()))
        .collect()
}

/// The paths that a relative import of `specifier` (with no extension) from `packages/notes` would have read: the
/// path, with each extension, its `package.json`, and its `index` file with each extension.
fn candidates(specifier: &str, extensions: &[&str]) -> Vec<String> {
    candidates_in("packages/notes", specifier, extensions)
}

/// As [`candidates`], for an import from the directory `dir` (relative to the app).
fn candidates_in(dir: &str, specifier: &str, extensions: &[&str]) -> Vec<String> {
    let base = format!("{dir}/{specifier}");
    let mut paths = vec![base.clone(), format!("{base}/package.json")];
    paths.extend(extensions.iter().map(|ext| format!("{base}{ext}")));
    paths.extend(extensions.iter().map(|ext| format!("{base}/index{ext}")));
    paths
}

/// Review of Task 19 (probes c1, c3, c4): the paths come from the resolver's own options: the extension aliases of
/// Rolldown (`./h.js` is also `h.ts` and `h.tsx`), and a directory's `package.json` (its `main` too). A Create of the
/// file that the resolver then finds builds the bundle.
#[tokio::test]
async fn the_paths_of_a_missing_import_follow_the_options_of_the_resolver() {
    let app = app();
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './helpers.js'\nexport const y = x\n");
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    for path in ["helpers.js", "helpers.ts", "helpers.tsx"] {
        assert!(files.contains(&server.join(path)), "{path}: {files:#?}");
    }
    write(app.path(), "packages/notes/server/helpers.ts", "export const x = 1\n");
    let (result, files) = server_module_files(app.path()).await;
    result.unwrap();
    assert_eq!(files, [server.join("helpers.ts"), server.join("index.ts")]);

    let app = self::app();
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './dir'\nexport const y = x\n");
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    assert!(files.contains(&server.join("dir/package.json")) && files.contains(&server.join("dir/index.ts")), "{files:#?}");
    write(app.path(), "packages/notes/server/dir/package.json", r#"{ "main": "main.ts" }"#);
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err(), "the main file is missing");
    assert!(files.contains(&server.join("dir/main.ts")), "the main of the package.json: {files:#?}");
    write(app.path(), "packages/notes/server/dir/main.ts", "export const x = 1\n");
    let (result, files) = server_module_files(app.path()).await;
    result.unwrap();
    assert!(files.contains(&server.join("dir/main.ts")), "{files:#?}");

    let app = self::app();
    let package = app.path().canonicalize().unwrap().join("packages/notes");
    write(app.path(), "packages/notes/schema.ts", "import { x } from './h.js'\nexport default x\n");
    let (result, files) = ferrobase_build::build_schema_bundle_with_files(app.path(), "notes").await;
    assert!(result.is_err());
    assert!(files.contains(&package.join("h.ts")), "{files:#?}");
}

/// Review of Task 20 (probes c2 and c5 to c8): more forms of a relative import that found no file. Each list has the
/// path that a Create then gives, so that the Create builds the server bundle again.
#[tokio::test]
async fn the_paths_of_a_missing_import_of_the_review_of_task_20() {
    let has = |files: &[std::path::PathBuf], path: &Path| assert!(files.contains(&path.to_path_buf()), "{}: {files:#?}", path.display());

    // c2: a path outside the server directory.
    let app = self::app();
    let root = app.path().canonicalize().unwrap();
    write(app.path(), "packages/notes/server/index.ts", "import { x } from '../lib/shared/h'\nexport const y = x\n");
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    has(&files, &root.join("packages/notes/lib/shared/h.ts"));
    has(&files, &root.join("packages/notes/lib/shared/h/index.ts"));

    // c5: the `main` of a directory's package.json names a directory: the resolver reads its index file.
    let app = self::app();
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './dir'\nexport const y = x\n");
    write(app.path(), "packages/notes/server/dir/package.json", r#"{ "main": "lib" }"#);
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    has(&files, &server.join("dir/lib/index.ts"));
    write(app.path(), "packages/notes/server/dir/lib/index.ts", "export const x = 1\n");
    let (result, files) = server_module_files(app.path()).await;
    result.unwrap();
    has(&files, &server.join("dir/lib/index.ts"));

    // c6: `module` and `main`, both missing.
    let app = self::app();
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './dir'\nexport const y = x\n");
    write(app.path(), "packages/notes/server/dir/package.json", r#"{ "main": "m.ts", "module": "esm.ts" }"#);
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    has(&files, &server.join("dir/m.ts"));
    has(&files, &server.join("dir/esm.ts"));

    // c7: `.mjs` is also `.mts`.
    let app = self::app();
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './q.mjs'\nexport const y = x\n");
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    has(&files, &server.join("q.mts"));
    write(app.path(), "packages/notes/server/q.mts", "export const x = 1\n");
    let (result, files) = server_module_files(app.path()).await;
    result.unwrap();
    assert_eq!(files, [server.join("index.ts"), server.join("q.mts")]);

    // c8: a directory with no index file.
    let app = self::app();
    let server = app.path().canonicalize().unwrap().join("packages/notes/server");
    write(app.path(), "packages/notes/server/index.ts", "import { x } from './d2'\nexport const y = x\n");
    write(app.path(), "packages/notes/server/d2/other.ts", "export const y = 1\n");
    let (result, files) = server_module_files(app.path()).await;
    assert!(result.is_err());
    has(&files, &server.join("d2/index.ts"));
    has(&files, &server.join("d2.ts"));
}

const SERVER_EXTENSIONS: [&str; 5] = [".ts", ".tsx", ".mjs", ".js", ".json"];
const SCHEMA_EXTENSIONS: [&str; 4] = [".ts", ".mjs", ".js", ".json"];

/// One case of a failed bundle: its name, the files that it writes (path, text), a part of the error, and the
/// expected list (relative to the app).
type FailedCase = (&'static str, &'static [(&'static str, &'static str)], &'static str, Vec<String>);

/// Review of Task 18 (probes s1 to s4, s6): a failed server bundle names each file that it read, and, for a relative
/// import that found no file, each path that would have resolved it: a Create of one of them builds it again.
#[tokio::test]
async fn a_failed_server_bundle_names_the_paths_of_a_missing_import() {
    let cases: [FailedCase; 6] = [
        (
            "s1",
            &[("packages/notes/server/index.ts", "export const x = {\n")],
            "packages/notes/server/index.ts:2:1",
            vec!["packages/notes/server/index.ts".into()],
        ),
        (
            "s2",
            &[("packages/notes/server/index.ts", "import { x } from './missing'\nexport const y = x\n")],
            "Could not resolve './missing'",
            [candidates_in("packages/notes/server", "missing", &SERVER_EXTENSIONS), vec!["packages/notes/server/index.ts".into()]].concat(),
        ),
        (
            "s3",
            &[
                ("packages/notes/server/index.ts", "import { x } from './a'\nexport const z = x\n"),
                ("packages/notes/server/a.ts", "import { y } from './nope'\nexport const x = y\n"),
            ],
            "Could not resolve './nope'",
            [
                vec!["packages/notes/server/a.ts".to_string()],
                candidates_in("packages/notes/server", "nope", &SERVER_EXTENSIONS),
                vec!["packages/notes/server/index.ts".into()],
            ]
            .concat(),
        ),
        (
            // A bare specifier gives no paths: the session builds again for each Create beside a file that the
            // bundles read while the last load failed (`Layout::backend_failed`).
            "s4",
            &[
                ("tsconfig.json", r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@h/*": ["./wrong/*"] } } }"#),
                ("packages/notes/server/helpers/a.ts", "export const a = 1\n"),
                ("packages/notes/server/index.ts", "import { a } from '@h/a'\nexport const y = a\n"),
            ],
            "Could not resolve '@h/a'",
            vec!["packages/notes/server/index.ts".into(), "tsconfig.json".into()],
        ),
        (
            "s6",
            &[
                ("packages/notes/server/index.ts", "import t from './data.json'\nexport const y = t\n"),
                ("packages/notes/server/data.json", "{ bad json"),
            ],
            "data.json:1:3",
            vec!["packages/notes/server/data.json".into(), "packages/notes/server/index.ts".into()],
        ),
        (
            "s2 through a parent directory",
            &[("packages/notes/server/index.ts", "import { x } from '../server/lib'\nexport const y = x\n")],
            "Could not resolve '../server/lib'",
            [candidates_in("packages/notes/server", "lib", &SERVER_EXTENSIONS), vec!["packages/notes/server/index.ts".into()]].concat(),
        ),
    ];
    for (name, writes, error, expected) in cases {
        let app = app();
        for (file, text) in writes {
            write(app.path(), file, text);
        }
        let (result, files) = server_module_files(app.path()).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains(error), "{name}: {message}");
        let mut expected = expected;
        expected.sort_by(|a, b| Path::new(a).cmp(Path::new(b)));
        assert_eq!(relative_files(app.path(), &files), expected, "{name}");
    }
}

/// Review of Task 18 (probe s5): a tsconfig that the bundle read names the files of its `extends` chain (a JSON file
/// with comments and trailing commas, an `extends` with no `.json`, an `extends` list).
#[tokio::test]
async fn the_server_bundle_names_the_tsconfig_files_that_a_tsconfig_extends() {
    let app = app();
    write(
        app.path(),
        "tsconfig.base.json",
        "{\n  // The paths of the server code.\n  \"extends\": \"./tsconfig.paths\",\n  \"compilerOptions\": { \"baseUrl\": \"packages/notes/server\", },\n}\n",
    );
    write(app.path(), "tsconfig.paths.json", r#"{ "compilerOptions": { "paths": { "@h/*": ["./helpers/*"] } } }"#);
    write(app.path(), "tsconfig.json", r#"{ "extends": ["./tsconfig.base.json"] }"#);
    write(app.path(), "packages/notes/server/helpers/a.ts", "export const a = 1\n");
    write(app.path(), "packages/notes/server/index.ts", "import { a } from '@h/a'\nexport const y = a\n");
    let (result, files) = server_module_files(app.path()).await;
    result.unwrap();
    assert_files(&files);
    assert_eq!(
        relative_files(app.path(), &files),
        [
            "packages/notes/server/helpers/a.ts",
            "packages/notes/server/index.ts",
            "tsconfig.base.json",
            "tsconfig.json",
            "tsconfig.paths.json"
        ]
    );
}

/// Review of Task 18 (probes s7 to s10): the same for a schema bundle; a refused import gives no paths.
#[tokio::test]
async fn a_failed_schema_bundle_names_the_paths_of_a_missing_import() {
    let cases: [FailedCase; 4] = [
        ("s7", &[("packages/notes/schema.ts", "export default {\n")], "schema.ts:2:1", vec!["packages/notes/schema.ts".into()]),
        (
            "s8",
            &[
                ("packages/notes/schema.ts", "import { x } from './h'\nexport default x\n"),
                ("packages/notes/h.ts", "import _ from 'lodash'\nexport const x = _\n"),
            ],
            "imports \"lodash\"",
            vec!["packages/notes/h.ts".into(), "packages/notes/schema.ts".into()],
        ),
        (
            "s9",
            &[("packages/notes/schema.ts", "import { x } from './nope'\nexport default x\n")],
            "Could not resolve './nope'",
            [candidates("nope", &SCHEMA_EXTENSIONS), vec!["packages/notes/schema.ts".into()]].concat(),
        ),
        (
            "s10",
            &[
                ("packages/notes/schema.ts", "import { x } from '../other/h'\nexport default x\n"),
                ("packages/other/h.ts", "export const x = 1\n"),
            ],
            "imports \"../other/h\"",
            vec!["packages/notes/schema.ts".into()],
        ),
    ];
    for (name, writes, error, expected) in cases {
        let app = app();
        for (file, text) in writes {
            write(app.path(), file, text);
        }
        let (result, files) = ferrobase_build::build_schema_bundle_with_files(app.path(), "notes").await;
        let message = format!("{:#}", result.unwrap_err());
        assert!(message.contains(error), "{name}: {message}");
        let own: Vec<String> = relative_files(app.path(), &files).into_iter().filter(|file| !file.starts_with("OUT:")).collect();
        let mut expected = expected;
        expected.sort_by(|a, b| Path::new(a).cmp(Path::new(b)));
        assert_eq!(own, expected, "{name}");
    }
}
