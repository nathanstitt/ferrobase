//! Server code that imports client code (G77, Task 2 of plan wrong-side-imports): the fixed client modules `react-native`,
//! `one`, `react-dom` (but its `server` and `static` forms, Q13) and `ferrobase:packages` give `client_code_imported`
//! with the import chain, before any other error of the build. Task 3: each file of a `client.only` folder of the own
//! package or of a peer gives the same error, by each path to it.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use ferrobase_build::{
    BuildError, ImportingPackage, PackageImports, ServerBundle, ServerPackageInput, build_server_bundle_with_files,
    build_server_bundle_with_imports, parse_exports,
};

const INDEX: &str = "packages/notes/server/index.ts";
const VIEW: &str = "packages/notes/server/lib/view.ts";
const INDEX_OF_VIEW: &str = "import { hooks } from 'ferrobase:server'\nimport { view } from './lib/view'\nhooks.use(view)\n";

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    for (relative, text) in files {
        write(dir.path(), relative, text);
    }
    dir
}

/// `node_modules/react-native`, in Flow as the real one is: a parse of its text fails.
const REACT_NATIVE: [(&str, &str); 3] = [
    ("node_modules/react-native/package.json", r#"{"name":"react-native","version":"0.81.0","main":"index.js"}"#),
    ("node_modules/react-native/index.js", "// @flow\ntype T = {| a: number |}\nexport const View = 1\n"),
    ("node_modules/react-native/Libraries/Utilities/Platform.js", "// @flow\ntype T = {| a: number |}\nexport const OS = 'ios'\n"),
];

/// `node_modules/react-dom` with the shape of react-dom 19: an `exports` map with a `browser` condition, `server` and
/// `static` files that require `./cjs/…` files, which require `react-dom` itself.
fn react_dom() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "node_modules/react-dom/package.json",
            r#"{"name":"react-dom","version":"19.3.0","main":"index.js","exports":{
                ".":"./index.js",
                "./client":{"browser":"./client.js","default":"./client.js"},
                "./profiling":"./profiling.js",
                "./server":{"browser":"./server.browser.js","default":"./server.node.js"},
                "./server.browser":"./server.browser.js",
                "./server.node":"./server.node.js",
                "./static":{"browser":"./static.browser.js","default":"./static.node.js"},
                "./static.browser":"./static.browser.js",
                "./package.json":"./package.json"}}"#,
        ),
        ("node_modules/react-dom/index.js", "'use strict';\nexports.version = '19.3.0';\n"),
        (
            "node_modules/react-dom/client.js",
            "'use strict';\nvar d = require('react-dom');\nexports.createRoot = function () { return d; };\n",
        ),
        ("node_modules/react-dom/profiling.js", "'use strict';\nexports.profiling = true;\n"),
        (
            "node_modules/react-dom/server.browser.js",
            "'use strict';\nmodule.exports = require('./cjs/react-dom-server.browser.production.js');\n",
        ),
        (
            "node_modules/react-dom/server.node.js",
            "'use strict';\nmodule.exports = require('./cjs/react-dom-server.browser.production.js');\n",
        ),
        (
            "node_modules/react-dom/static.browser.js",
            "'use strict';\nmodule.exports = require('./cjs/react-dom-static.browser.production.js');\n",
        ),
        (
            "node_modules/react-dom/static.node.js",
            "'use strict';\nmodule.exports = require('./cjs/react-dom-static.browser.production.js');\n",
        ),
        (
            "node_modules/react-dom/cjs/react-dom-server.browser.production.js",
            "'use strict';\nvar ReactDOM = require(\"react-dom\");\nexports.renderToString = function (x) { return String(x) + ReactDOM.version; };\n",
        ),
        (
            "node_modules/react-dom/cjs/react-dom-static.browser.production.js",
            "'use strict';\nvar ReactDOM = require(\"react-dom\");\nexports.prerender = function (x) { return String(x) + ReactDOM.version; };\n",
        ),
    ]
}

async fn build(app: &Path) -> Result<ServerBundle, BuildError> {
    let dir: PathBuf = app.join("packages/notes");
    let inputs = [ServerPackageInput {
        name: "notes",
        dir: &dir,
        entry: Some("server/index.ts"),
        version: "1.2.3",
        fields_module: None,
        seed: None,
    }];
    build_server_bundle_with_files(app, &inputs, "app").await.0
}

/// The result in words for an assertion message.
fn describe(result: &Result<ServerBundle, BuildError>) -> String {
    match result {
        Ok(bundle) => format!("Ok(modules {:?})", bundle.modules.iter().map(|m| m.file.as_str()).collect::<Vec<_>>()),
        Err(error) => format!("{error:?}"),
    }
}

/// The importer, the import, the why and the chain of a `client_code_imported` error.
fn client_code(result: &Result<ServerBundle, BuildError>) -> Option<(&str, &str, &str, &[String])> {
    match result {
        Err(BuildError::ClientCodeImported { importer, import, why, chain }) => Some((importer, import, why, chain)),
        _ => None,
    }
}

/// The view file imports the fixed client module `specifier` as a value.
fn view_importing(specifier: &str) -> String {
    format!("import * as m from '{specifier}'\nexport const view = m\n")
}

#[tokio::test]
async fn each_client_module_is_refused_with_its_chain() {
    let specifiers = [
        "react-native",
        "react-native/Libraries/Utilities/Platform",
        "react-dom",
        "react-dom/client",
        "react-dom/profiling",
        "one",
        "one/router",
        "ferrobase:packages",
        "ferrobase:packages/file/x",
    ];
    let mut rows: Vec<(&str, String)> = specifiers.into_iter().map(|specifier| (specifier, view_importing(specifier))).collect();
    // The other forms of an import (review M3 of Task 2): a literal `import()`, a value re-export, `export *`.
    rows.push(("react-native", "export const view = () => import('react-native')\n".to_string()));
    rows.push(("react-native", "export { View } from 'react-native'\nexport const view = 1\n".to_string()));
    rows.push(("one", "export * from 'one'\nexport const view = 1\n".to_string()));
    // Each row is built before the one assertion, so a red names each row that fails.
    let mut wrong = Vec::new();
    for (specifier, view) in rows {
        let mut files: Vec<(&str, &str)> = vec![(INDEX, INDEX_OF_VIEW), (VIEW, &view)];
        files.extend(REACT_NATIVE);
        files.extend(react_dom());
        let dir = app(&files);
        let result = build(dir.path()).await;
        let found =
            client_code(&result).map(|(importer, import, why, chain)| (importer, import, why.ends_with("is a client module"), chain));
        let expected = [INDEX, VIEW, specifier].map(String::from);
        let message = result.as_ref().err().map_or_default(ToString::to_string);
        if found != Some((VIEW, specifier, true, &expected[..]))
            || !message.contains(&format!("import chain: {INDEX} > {VIEW} > {specifier}"))
        {
            wrong.push(format!("{view:?}: {}", describe(&result)));
        }
    }
    assert!(wrong.is_empty(), "expected ClientCodeImported with the chain, got:\n{}", wrong.join("\n"));
}

#[tokio::test]
async fn the_refusal_comes_before_the_accidental_errors() {
    let view = "import { View } from 'react-native'\nimport { AsyncLocalStorage } from 'node:async_hooks'\nexport const view = [View, AsyncLocalStorage]\n";
    let mut files: Vec<(&str, &str)> = vec![(INDEX, INDEX_OF_VIEW), (VIEW, view)];
    files.extend(REACT_NATIVE);
    let dir = app(&files);
    let result = build(dir.path()).await;
    let found = client_code(&result);
    assert!(found.is_some(), "Flow and node:async_hooks: expected ClientCodeImported, got {}", describe(&result));
    assert_eq!(found.map(|(_, import, _, _)| import), Some("react-native"));

    // `one` is not installed: the refusal comes before the resolve.
    let view = view_importing("one");
    let dir = app(&[(INDEX, INDEX_OF_VIEW), (VIEW, &view)]);
    let result = build(dir.path()).await;
    assert!(client_code(&result).is_some(), "one not installed: expected ClientCodeImported, got {}", describe(&result));
}

#[tokio::test]
async fn an_alias_to_a_client_module_is_refused() {
    let tsconfig = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"rn": ["./node_modules/react-native/index.js"]}}}"#;
    let view = view_importing("rn");
    let mut files: Vec<(&str, &str)> = vec![("tsconfig.json", tsconfig), (INDEX, INDEX_OF_VIEW), (VIEW, &view)];
    files.extend(REACT_NATIVE);
    let dir = app(&files);
    let result = build(dir.path()).await;
    let found = client_code(&result);
    assert!(found.is_some(), "rn: expected ClientCodeImported, got {}", describe(&result));
    let Some((importer, import, why, chain)) = found else { return };
    assert_eq!((importer, import, why), (VIEW, "rn", "react-native is a client module"));
    assert_eq!(chain[..2], [INDEX, VIEW]);
    assert!(chain.last().is_some_and(|last| last.ends_with("react-native/index.js")), "{chain:?}");
}

#[tokio::test]
async fn an_npm_module_that_imports_react_dom_is_refused() {
    let esm = r#"{"name":"mailer","version":"1.0.0","type":"module","main":"index.js"}"#;
    let cjs = r#"{"name":"mailer","version":"1.0.0","main":"index.js"}"#;
    let rows = [
        ("react-dom/client", esm, "import * as d from 'react-dom/client'\nexport const send = () => d\n"),
        ("react-dom", esm, "import * as d from 'react-dom'\nexport const send = () => d\n"),
        // A `require()` of a CommonJS module (review M3 of Task 2).
        ("react-dom/client", cjs, "'use strict';\nvar d = require('react-dom/client');\nexports.send = function () { return d; };\n"),
    ];
    let mut wrong = Vec::new();
    for (specifier, package, mailer) in rows {
        let index = "import { hooks } from 'ferrobase:server'\nimport { send } from 'mailer'\nhooks.use(send)\n";
        let mut files: Vec<(&str, &str)> =
            vec![(INDEX, index), ("node_modules/mailer/package.json", package), ("node_modules/mailer/index.js", mailer)];
        files.extend(react_dom());
        let dir = app(&files);
        let result = build(dir.path()).await;
        let found = client_code(&result).map(|(importer, import, _, chain)| (importer, import, chain));
        let expected = [INDEX, "node_modules/mailer/index.js", specifier].map(String::from);
        if found != Some(("node_modules/mailer/index.js", specifier, &expected[..])) {
            wrong.push(format!("{mailer:?}: {}", describe(&result)));
        }
    }
    assert!(wrong.is_empty(), "expected ClientCodeImported with the chain, got:\n{}", wrong.join("\n"));
}

#[tokio::test]
async fn react_dom_server_and_static_build() {
    let mailer_index = "import { hooks } from 'ferrobase:server'\nimport { send } from 'mailer'\nhooks.use(send)\n";
    let mailer = "import { renderToString } from 'react-dom/server'\nexport const send = () => renderToString('mail')\n";
    let mailer_package = r#"{"name":"mailer","version":"1.0.0","type":"module","main":"index.js"}"#;
    let builds: [(&str, Vec<(&str, &str)>); 4] = [
        (
            "react-dom/server",
            vec![
                (INDEX, INDEX_OF_VIEW),
                (VIEW, "import { renderToString } from 'react-dom/server'\nexport const view = renderToString('x')\n"),
            ],
        ),
        (
            "react-dom/static",
            vec![(INDEX, INDEX_OF_VIEW), (VIEW, "import { prerender } from 'react-dom/static'\nexport const view = prerender('x')\n")],
        ),
        (
            "react-dom/server.browser",
            vec![
                (INDEX, INDEX_OF_VIEW),
                (VIEW, "import { renderToString } from 'react-dom/server.browser'\nexport const view = renderToString('x')\n"),
            ],
        ),
        (
            "mailer > react-dom/server",
            vec![(INDEX, mailer_index), ("node_modules/mailer/package.json", mailer_package), ("node_modules/mailer/index.js", mailer)],
        ),
    ];
    for (label, mut files) in builds {
        files.extend(react_dom());
        let dir = app(&files);
        let result = build(dir.path()).await;
        assert!(result.is_ok(), "{label}: expected a build, got {}", describe(&result));
    }

    let tsconfig = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"rd": ["./node_modules/react-dom/index.js"]}}}"#;
    for (label, specifier) in [("react-dom", "react-dom"), ("react-dom/client", "react-dom/client"), ("alias rd", "rd")] {
        let view = view_importing(specifier);
        let mut files: Vec<(&str, &str)> = vec![("tsconfig.json", tsconfig), (INDEX, INDEX_OF_VIEW), (VIEW, &view)];
        files.extend(react_dom());
        let dir = app(&files);
        let result = build(dir.path()).await;
        let found = client_code(&result);
        assert!(found.is_some(), "{label}: expected ClientCodeImported, got {}", describe(&result));
        assert_eq!(
            found.map(|(importer, import, why, _)| (importer, import, why)),
            Some((VIEW, specifier, "react-dom is a client module"))
        );
    }
}

#[tokio::test]
async fn type_only_imports_are_no_imports() {
    let forms = [
        ("import type", "import type { V } from 'react-native'\nexport const view: V | null = null\n"),
        ("import { type V }", "import { type V } from 'react-native'\nexport const view: V | null = null\n"),
        ("export type { V } from", "export type { V } from 'react-native'\nexport const view = 1\n"),
        ("export { type V } from", "export { type V } from 'react-native'\nexport const view = 1\n"),
    ];
    for (label, view) in forms {
        let dir = app(&[(INDEX, INDEX_OF_VIEW), (VIEW, view)]);
        let result = build(dir.path()).await;
        assert!(result.is_ok(), "{label}: expected a build, got {}", describe(&result));
        let Ok(bundle) = &result else { continue };
        let named: Vec<&str> = bundle.modules.iter().filter(|m| m.code.contains("react-native")).map(|m| m.file.as_str()).collect();
        assert!(named.is_empty(), "{label}: the output names react-native in {named:?}");
    }

    // A value import whose name is used only as a type is a value import (ruling 9).
    let view = "import { View } from 'react-native'\nexport const view: View | null = null\n";
    let dir = app(&[(INDEX, INDEX_OF_VIEW), (VIEW, view)]);
    let result = build(dir.path()).await;
    assert!(client_code(&result).is_some(), "import {{ View }}: expected ClientCodeImported, got {}", describe(&result));
}

#[tokio::test]
async fn plain_react_stays_allowed() {
    let view =
        "import { useState } from 'react'\nimport { jsx } from 'react/jsx-runtime'\nexport const view = jsx('div', { s: useState(1) })\n";
    let index = "import { hooks } from 'ferrobase:server'\nimport { view } from './lib/view.tsx'\nhooks.use(view)\n";
    let dir = app(&[
        (INDEX, index),
        ("packages/notes/server/lib/view.tsx", view),
        (
            "node_modules/react/package.json",
            r#"{"name":"react","version":"19.3.0","main":"index.js","exports":{".":"./index.js","./jsx-runtime":"./jsx-runtime.js"}}"#,
        ),
        ("node_modules/react/index.js", "'use strict';\nexports.useState = function (v) { return [v]; };\n"),
        ("node_modules/react/jsx-runtime.js", "'use strict';\nexports.jsx = function (t, p) { return { t: t, p: p }; };\n"),
    ]);
    let result = build(dir.path()).await;
    assert!(result.is_ok(), "react: expected a build, got {}", describe(&result));
}

#[tokio::test]
async fn two_paths_give_one_chain() {
    let index = "import { hooks } from 'ferrobase:server'\nimport { b } from './b'\nimport { a } from './a'\nhooks.use([a, b])\n";
    let dir = app(&[
        (INDEX, index),
        ("packages/notes/server/b.ts", "import { view } from './lib/view'\nexport const b = view\n"),
        ("packages/notes/server/a.ts", "import { view } from './lib/view'\nexport const a = view\n"),
        (VIEW, &view_importing("react-dom")),
    ]);
    for round in 0..5 {
        let result = build(dir.path()).await;
        let found = client_code(&result);
        assert!(found.is_some(), "round {round}: expected ClientCodeImported, got {}", describe(&result));
        assert_eq!(
            found.map(|(_, _, _, chain)| chain.to_vec()),
            Some(vec![INDEX.to_string(), "packages/notes/server/a.ts".to_string(), VIEW.to_string(), "react-dom".to_string()]),
            "round {round}"
        );
    }
}

/// Two importers refused for two modules (review M4 of Task 2): each build names the first importer by name.
#[tokio::test]
async fn two_refused_importers_give_one_error() {
    let index = "import { hooks } from 'ferrobase:server'\nimport { b } from './b'\nimport { a } from './a'\nhooks.use([a, b])\n";
    let dir = app(&[
        (INDEX, index),
        ("packages/notes/server/b.ts", "import * as d from 'react-dom'\nexport const b = d\n"),
        ("packages/notes/server/a.ts", "import * as o from 'one'\nexport const a = o\n"),
    ]);
    for round in 0..5 {
        let result = build(dir.path()).await;
        let found = client_code(&result);
        assert_eq!(
            found.map(|(importer, import, _, chain)| (importer, import, chain.to_vec())),
            Some((
                "packages/notes/server/a.ts",
                "one",
                vec![INDEX.to_string(), "packages/notes/server/a.ts".to_string(), "one".to_string()]
            )),
            "round {round}: {}",
            describe(&result)
        );
    }
}

const CLIENT_A: &str = "packages/notes/client/a.tsx";
const SHARED_B: &str = "packages/notes/shared/b.ts";
const NOTES_CLIENT_WHY: &str = "packages/notes/client is a client-only folder of the package notes (client.only)";

/// The package `name` of the map at `packages/<name>`, with the npm name `@t/<name>`, the `exports` `exports`, its peers
/// (each with the npm name `@t/<peer>`) and the folders `client_only`.
fn map_package(app: &Path, name: &str, exports: &serde_json::Value, peers: (&[&str], &[&str]), client_only: &[&str]) -> ImportingPackage {
    let dir = app.join("packages").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let (required, optional) = peers;
    ImportingPackage {
        name: name.to_string(),
        npm: Some(format!("@t/{name}")),
        dir: dir.canonicalize().unwrap(),
        schema: None,
        exports: parse_exports(exports).unwrap(),
        required_peers: required.iter().map(|peer| (*peer).to_string()).collect(),
        optional_peers: optional.iter().map(|peer| (*peer).to_string()).collect(),
        peer_sources: required.iter().chain(optional).map(|peer| ((*peer).to_string(), format!("@t/{peer}"))).collect(),
        client_only: client_only.iter().map(|folder| (*folder).to_string()).collect(),
    }
}

/// The map of `notes` alone, with `client_only: ["client"]`.
fn notes_map(app: &Path) -> PackageImports {
    let notes = map_package(app, "notes", &serde_json::json!({}), (&[], &[]), &["client"]);
    PackageImports::new(vec![notes], BTreeMap::new(), Vec::new()).unwrap()
}

/// The server build of the package `notes` of `app` with the map `imports`: its entry `server/index.ts` and its
/// `seed.ts`, when they exist.
async fn build_notes(app: &Path, imports: &PackageImports) -> Result<ServerBundle, BuildError> {
    let dir: PathBuf = app.join("packages/notes");
    let inputs = [ServerPackageInput {
        name: "notes",
        dir: &dir,
        entry: dir.join("server/index.ts").is_file().then_some("server/index.ts"),
        version: "1.2.3",
        fields_module: None,
        seed: dir.join("seed.ts").is_file().then_some("seed.ts"),
    }];
    build_server_bundle_with_imports(app, &inputs, imports, "app").await.0
}

/// The importer, the import, the why and the chain of a `client_code_imported` error, owned, and whether the message
/// has the chain.
type Refusal = (String, String, String, Vec<String>, bool);

fn refusal(result: &Result<ServerBundle, BuildError>) -> Option<Refusal> {
    let (importer, import, why, chain) = client_code(result)?;
    let message = result.as_ref().err().map_or_default(ToString::to_string);
    let has_chain = message.contains(&format!("import chain: {}", chain.join(" > ")));
    Some((importer.to_string(), import.to_string(), why.to_string(), chain.to_vec(), has_chain))
}

/// One row of `a_client_only_file_is_refused_by_each_path`: its label, its files and the refusal.
type Row<'a> = (&'a str, Vec<(&'a str, &'a str)>, Option<Refusal>);

fn expected(importer: &str, import: &str, why: &str, chain: &[&str]) -> Option<Refusal> {
    Some((importer.to_string(), import.to_string(), why.to_string(), chain.iter().map(ToString::to_string).collect(), true))
}

/// Ruling 13 and G2: each server start (the entry, the seed, a data step) and each import form reaches the file of a
/// client-only folder only to be refused, with the chain from the start.
#[tokio::test]
async fn a_client_only_file_is_refused_by_each_path() {
    let client_a = "export const a = 'MARKER_CLIENT_A'\n";
    let index_of = |line: &str| format!("import {{ hooks }} from 'ferrobase:server'\n{line}\nhooks.use(a)\n");
    let relative = index_of("import { a } from '../client/a'");
    let own_npm = index_of("import { a } from '@t/notes/client/a'");
    let through_shared = index_of("import { b as a } from '../shared/b'");
    let dynamic = "import { hooks } from 'ferrobase:server'\nhooks.use(async () => (await import('../client/a')).a)\n";
    let seed = "import { a } from './client/a'\nexport default async function seed() { return a }\n";
    let step = "import { a } from '../client/a'\nexport default { up: () => a }\n";
    let step_file = "packages/notes/migrations/0002_x.data.ts";
    let rows: Vec<Row<'_>> = vec![
        ("relative", vec![(INDEX, &relative)], expected(INDEX, "../client/a", NOTES_CLIENT_WHY, &[INDEX, CLIENT_A])),
        ("own npm name", vec![(INDEX, &own_npm)], expected(INDEX, "@t/notes/client/a", NOTES_CLIENT_WHY, &[INDEX, CLIENT_A])),
        (
            "through shared",
            vec![(INDEX, &through_shared), (SHARED_B, "import { a } from '../client/a'\nexport const b = a\n")],
            expected(SHARED_B, "../client/a", NOTES_CLIENT_WHY, &[INDEX, SHARED_B, CLIENT_A]),
        ),
        (
            "export * in shared",
            vec![(INDEX, &through_shared), (SHARED_B, "export * from '../client/a'\nexport const b = 1\n")],
            expected(SHARED_B, "../client/a", NOTES_CLIENT_WHY, &[INDEX, SHARED_B, CLIENT_A]),
        ),
        (
            "seed",
            vec![("packages/notes/seed.ts", seed)],
            expected("packages/notes/seed.ts", "./client/a", NOTES_CLIENT_WHY, &["packages/notes/seed.ts", CLIENT_A]),
        ),
        ("data step", vec![(step_file, step)], expected(step_file, "../client/a", NOTES_CLIENT_WHY, &[step_file, CLIENT_A])),
        ("import()", vec![(INDEX, dynamic)], expected(INDEX, "../client/a", NOTES_CLIENT_WHY, &[INDEX, CLIENT_A])),
    ];
    let mut wrong = Vec::new();
    for (label, mut files, want) in rows {
        files.push((CLIENT_A, client_a));
        let dir = app(&files);
        let result = build_notes(dir.path(), &notes_map(dir.path())).await;
        let found = refusal(&result);
        if found != want {
            wrong.push(format!("{label}: expected {want:?}, got {}", describe(&result)));
        }
    }
    assert!(wrong.is_empty(), "expected ClientCodeImported, got:\n{}", wrong.join("\n"));
}

/// Ruling 5a: an entry of a peer by its npm name, whose file is in a client-only folder of the peer, is refused, also
/// with `?optional`; the owner of the folder is the peer. A file of the peer's `shared/` builds.
#[tokio::test]
async fn a_peer_entry_in_a_client_only_folder_is_refused() {
    // `./picker` hides the folder: its key does not say `client`, so only the check of the resolved file refuses it.
    let crm_exports = serde_json::json!({"./client/*": "./client/*", "./shared/*": "./shared/*", "./picker": "./client/picker.ts"});
    let files = [
        ("packages/crm/client/picker.ts", "export const picker = 'MARKER_CRM_PICKER'\n"),
        ("packages/crm/shared/fmt.ts", "export const fmt = (x: string): string => x\n"),
    ];
    let crm_why = "packages/crm/client is a client-only folder of the package crm (client.only)";
    let required = "import { hooks } from 'ferrobase:server'\nimport { picker } from '@t/crm/client/picker'\nhooks.use(picker)\n";
    let optional =
        "import { hooks } from 'ferrobase:server'\nimport picker from '@t/crm/client/picker?optional'\nhooks.use(picker?.picker)\n";
    let shared = "import { hooks } from 'ferrobase:server'\nimport { fmt } from '@t/crm/shared/fmt'\nhooks.use(fmt('x'))\n";
    let hidden = "import { hooks } from 'ferrobase:server'\nimport { picker } from '@t/crm/picker'\nhooks.use(picker)\n";
    let rows: [(&str, &str, bool, Option<Refusal>); 4] = [
        ("required", required, false, expected(INDEX, "@t/crm/client/picker", crm_why, &[INDEX, "packages/crm/client/picker.ts"])),
        ("hidden by exports", hidden, false, expected(INDEX, "@t/crm/picker", crm_why, &[INDEX, "packages/crm/client/picker.ts"])),
        ("?optional", optional, true, expected(INDEX, "@t/crm/client/picker?optional", crm_why, &[INDEX, "packages/crm/client/picker.ts"])),
        ("shared", shared, false, None),
    ];
    let mut wrong = Vec::new();
    for (label, index, is_optional, want) in rows {
        let mut all = files.to_vec();
        all.push((INDEX, index));
        let dir = app(&all);
        let peers: (&[&str], &[&str]) = if is_optional { (&[], &["crm"]) } else { (&["crm"], &[]) };
        let notes = map_package(dir.path(), "notes", &serde_json::json!({}), peers, &[]);
        let crm = map_package(dir.path(), "crm", &crm_exports, (&[], &[]), &["client"]);
        let imports = PackageImports::new(vec![notes, crm], BTreeMap::new(), Vec::new()).unwrap();
        let result = build_notes(dir.path(), &imports).await;
        let found = refusal(&result);
        if found != want || (want.is_none() && result.is_err()) {
            wrong.push(format!("{label}: expected {want:?}, got {}", describe(&result)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Ruling 4: a link is judged by the file that it leads to, never by its name.
#[tokio::test]
async fn a_link_is_judged_where_it_leads() {
    let index = |import: &str| format!("import {{ hooks }} from 'ferrobase:server'\nimport {{ x }} from '{import}'\nhooks.use(x)\n");
    let into_client = index("../shared/x");
    let dir = app(&[(INDEX, &into_client), ("packages/notes/client/x.ts", "export const x = 'MARKER_CLIENT_X'\n")]);
    std::fs::create_dir_all(dir.path().join("packages/notes/shared")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("packages/notes/client/x.ts"), dir.path().join("packages/notes/shared/x.ts")).unwrap();
    let result = build_notes(dir.path(), &notes_map(dir.path())).await;
    let into = refusal(&result);

    let out_of_client = index("../client/y");
    let dir = app(&[(INDEX, &out_of_client), ("packages/notes/shared/y.ts", "export const x = 'MARKER_SHARED_Y'\n")]);
    std::fs::create_dir_all(dir.path().join("packages/notes/client")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("packages/notes/shared/y.ts"), dir.path().join("packages/notes/client/y.ts")).unwrap();
    let out = build_notes(dir.path(), &notes_map(dir.path())).await;

    assert_eq!(
        (into, out.as_ref().map(|_| ()).map_err(ToString::to_string)),
        (expected(INDEX, "../shared/x", NOTES_CLIENT_WHY, &[INDEX, "packages/notes/client/x.ts"]), Ok(())),
        "{}",
        describe(&out)
    );
}

/// G3, ruling 8: a type-only import of a file of a client-only folder is no import: the build passes, and the output
/// holds nothing of the file.
#[tokio::test]
async fn a_type_only_import_of_a_client_file_is_no_import() {
    let client_p = "export type P = { a: number }\nconsole.log('MARKER_CLIENT_P')\n";
    let mut wrong = Vec::new();
    for import in ["import { type P } from '../client/p'", "import type { P } from '../client/p'"] {
        let index = format!("import {{ hooks }} from 'ferrobase:server'\n{import}\nconst p: P | null = null\nhooks.use(p)\n");
        let dir = app(&[(INDEX, &index), ("packages/notes/client/p.ts", client_p)]);
        let result = build_notes(dir.path(), &notes_map(dir.path())).await;
        let named =
            result.as_ref().map(|bundle| bundle.modules.iter().any(|m| m.code.contains("MARKER_CLIENT_P") || m.code.contains("client/p")));
        if named.as_ref().ok() != Some(&false) {
            wrong.push(format!("{import}: {}", describe(&result)));
        }
    }
    assert!(wrong.is_empty(), "expected a build that names no client/p, got:\n{}", wrong.join("\n"));
}

/// Q11 (Task 4): a folder of `ferrobase.clientOnly` is client-only for the server build: a server file that reaches a
/// file in it through a tsconfig alias or a relative path, also through a shell file outside the folder, is refused,
/// with the app as the owner of the folder. A shell file outside the folder builds.
#[tokio::test]
async fn a_shell_client_folder_is_refused() {
    let tsconfig = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./*"]}}}"#;
    let index = |import: &str| format!("import {{ hooks }} from 'ferrobase:server'\nimport {{ x }} from '{import}'\nhooks.use(x)\n");
    let why = "components is a client-only folder of the app (ferrobase.clientOnly)";
    let relative = "../../../components/x";
    let rows = [
        ("~/components/x", expected(INDEX, "~/components/x", why, &[INDEX, "components/x.ts"])),
        (relative, expected(INDEX, relative, why, &[INDEX, "components/x.ts"])),
        ("~/lib/z", expected("lib/z.ts", "../components/x", why, &[INDEX, "lib/z.ts", "components/x.ts"])),
        ("~/lib/y", None),
    ];
    let mut wrong = Vec::new();
    for (import, want) in rows {
        let index = index(import);
        let dir = app(&[
            ("tsconfig.json", tsconfig),
            (INDEX, &index),
            ("components/x.ts", "export const x = 'MARKER_SHELL_COMPONENT'\n"),
            ("lib/y.ts", "export const x = 'MARKER_SHELL_LIB'\n"),
            ("lib/z.ts", "import { x as component } from '../components/x'\nexport const x = component\n"),
        ]);
        let notes = map_package(dir.path(), "notes", &serde_json::json!({}), (&[], &[]), &[]);
        let imports = PackageImports::new(vec![notes], BTreeMap::new(), vec!["components".to_string()]).unwrap();
        let result = build_notes(dir.path(), &imports).await;
        let found = refusal(&result);
        if found != want || (want.is_none() && result.is_err()) {
            wrong.push(format!("{import}: expected {want:?}, got {}", describe(&result)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The security checklist of plan wrong-side-imports: a folder of the app whose real directory (a link changed after
/// the load) is a package directory fails the build, never a silent drop and never a folder of the package.
#[tokio::test]
async fn a_shell_client_folder_that_leads_into_a_package_fails_the_build() {
    let dir = app(&[(INDEX, "import { hooks } from 'ferrobase:server'\nhooks.use(1)\n")]);
    std::os::unix::fs::symlink(dir.path().join("packages/notes"), dir.path().join("ui")).unwrap();
    let notes = map_package(dir.path(), "notes", &serde_json::json!({}), (&[], &[]), &[]);
    let imports = PackageImports::new(vec![notes], BTreeMap::new(), vec!["ui".to_string()]).unwrap();
    let result = build_notes(dir.path(), &imports).await;
    let codes: Vec<String> =
        result.as_ref().err().map_or_default(|error| error.diagnostics().into_iter().map(|diagnostic| diagnostic.code).collect());
    assert_eq!(codes, ["server_bundle_failed"], "{}", describe(&result));
}
