//! Server code that imports client code (G77, Task 2 of plan wrong-side-imports): the fixed client modules `react-native`,
//! `one`, `react-dom` (but its `server` and `static` forms, Q13) and `ferrobase:packages` give `client_code_imported`
//! with the import chain, before any other error of the build.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, ServerBundle, ServerPackageInput, build_server_bundle_with_files};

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
