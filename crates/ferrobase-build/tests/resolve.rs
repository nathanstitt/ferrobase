//! Module resolution of the web build: platform files, package export conditions, and the paths of
//! the app's `tsconfig.json`. Each test builds a small app in a temporary directory and finds out
//! which file was bundled by a marker string that only that file holds.
use std::path::{Path, PathBuf};

use ferrobase_build::BuildError;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// A temporary app. Its `node_modules` is a directory with a link for each package of the example's
/// `node_modules` (One, React and their dependencies), so that the test can add fake packages beside them.
fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::write(dir.path().join("package.json"), "{\"name\": \"t\", \"type\": \"module\"}").unwrap();
    let modules = dir.path().join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(repo().join("example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        std::os::unix::fs::symlink(entry.path().canonicalize().unwrap(), modules.join(entry.file_name())).unwrap();
    }
    for (name, source) in files {
        write(dir.path(), name, source);
    }
    dir
}

fn write(root: &Path, name: &str, source: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, source).unwrap();
}

/// `export default "<marker>"`: a module that the output holds if and only if it was bundled.
fn marker(name: &str) -> String {
    format!("export default \"{name}\"\n")
}

/// A route that imports `specifier` and uses the value.
fn page(specifier: &str) -> String {
    format!("import value from '{specifier}'\nexport default function Page() {{ return String(value) }}\n")
}

/// Every file under the output directory, as text (relative path, content).
fn read_all(out: &Path) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = walkdir::WalkDir::new(out)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            (
                e.path().strip_prefix(out).unwrap().to_string_lossy().into_owned(),
                String::from_utf8_lossy(&std::fs::read(e.path()).unwrap()).into_owned(),
            )
        })
        .collect();
    files.sort();
    files
}

struct Built {
    files: Vec<(String, String)>,
}

impl Built {
    fn has(&self, marker: &str) -> bool {
        self.files.iter().any(|(_, code)| code.contains(marker))
    }
}

/// Builds the web app, and checks that no output file holds a path of this machine.
async fn try_build(app: &tempfile::TempDir) -> Result<Built, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() }).await?;
    let files = read_all(out.path());
    for root in [app.path().to_path_buf(), app.path().canonicalize().unwrap(), out.path().to_path_buf(), out.path().canonicalize().unwrap()]
    {
        let root = root.to_string_lossy().into_owned();
        for (name, code) in &files {
            assert!(!code.contains(&root), "{name} holds the path {root}");
        }
    }
    Ok(Built { files })
}

async fn build(app: &tempfile::TempDir) -> Built {
    try_build(app).await.unwrap_or_else(|e| panic!("the build failed: {e}"))
}

async fn build_error(app: &tempfile::TempDir) -> String {
    match try_build(app).await {
        Ok(_) => panic!("the build must fail"),
        Err(error) => error.to_string(),
    }
}

/// An app whose only route imports `specifier`, with `files` beside it. The build must hold the
/// marker `expected` and none of the markers `others`.
async fn picks(specifier: &str, files: &[(&str, &str)], expected: &str, others: &[&str]) {
    let mut all: Vec<(String, String)> = vec![("app/index.tsx".into(), page(specifier))];
    all.extend(files.iter().map(|(n, m)| ((*n).to_string(), marker(m))));
    let refs: Vec<(&str, &str)> = all.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect();
    let built = build(&app_with(&refs)).await;
    assert!(built.has(expected), "{specifier} with {files:?}: {expected} is not in the build");
    for other in others {
        assert!(!built.has(other), "{specifier} with {files:?}: {other} is in the build");
    }
}

// Platform files.

#[tokio::test]
async fn a_web_file_wins_over_the_plain_file_and_native_files_are_never_used() {
    picks(
        "../Button",
        &[
            ("Button.tsx", "M_PLAIN"),
            ("Button.web.tsx", "M_WEB"),
            ("Button.native.tsx", "M_NATIVE"),
            ("Button.ios.tsx", "M_IOS"),
            ("Button.android.tsx", "M_ANDROID"),
        ],
        "M_WEB",
        &["M_PLAIN", "M_NATIVE", "M_IOS", "M_ANDROID"],
    )
    .await;
    // The plain file is used when there is no web file, and still never a native one.
    picks(
        "../Button",
        &[("Button.tsx", "M_PLAIN"), ("Button.native.tsx", "M_NATIVE"), ("Button.ios.ts", "M_IOS")],
        "M_PLAIN",
        &["M_NATIVE", "M_IOS"],
    )
    .await;
}

/// One's order (`vxrn/src/constants.ts`, `webExtensions`): `.web.tsx`, `.web.ts`, `.web.mjs`,
/// `.web.js`, `.mjs`, `.js`, `.ts`, `.tsx`, `.json`, with `.web.jsx` last of the web files and `.jsx` after `.tsx`.
#[tokio::test]
async fn the_extensions_are_tried_in_the_order_of_one() {
    let order = ["m.web.tsx", "m.web.ts", "m.web.mjs", "m.web.js", "m.web.jsx", "m.mjs", "m.js", "m.ts", "m.tsx", "m.jsx", "m.json"];
    for first in 0..order.len() - 1 {
        // The file at `first` must win over all files that follow it.
        let files: Vec<(String, String)> =
            order[first..].iter().map(|n| (n.to_string(), format!("M_{}_END", n.replace('.', "_")))).collect();
        let mut all: Vec<(String, String)> = vec![("app/index.tsx".into(), page("../m"))];
        all.extend(
            files.iter().map(|(n, m)| (n.clone(), if n.ends_with(".json") { "{\"a\": \"M_m_json_END\"}".into() } else { marker(m) })),
        );
        let refs: Vec<(&str, &str)> = all.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect();
        let built = build(&app_with(&refs)).await;
        for (name, m) in &files {
            let expected = name == order[first];
            let m = if name.ends_with(".json") { "M_m_json_END".to_string() } else { m.clone() };
            assert_eq!(built.has(&m), expected, "files {:?}: {name}", &order[first..]);
        }
    }
}

/// A package that ships a directory whose index is `index.jsx` (as gluestack's
/// `@gluestack-ui/utils/nativewind-utils/withStyleContext/index.jsx` does), imported as the directory and with no
/// extension, resolves on the web; its JSX is transformed; the native files beside it are never used.
#[tokio::test]
async fn a_package_directory_whose_index_is_jsx_resolves_on_the_web() {
    let jsx = "export default function Widget() { return <div>M_JSX_INDEX</div> }\n";
    for specifier in ["@acme/ui/withStyleContext", "@acme/ui/withStyleContext/index"] {
        let route = format!(
            "import Widget from '{specifier}'\nimport plain from '../plain'\nexport default function Page() {{ return [Widget, plain] }}\n"
        );
        let app = app_with(&[
            ("node_modules/@acme/ui/package.json", "{\"name\": \"@acme/ui\", \"version\": \"1.0.0\"}"),
            ("node_modules/@acme/ui/withStyleContext/index.jsx", jsx),
            ("node_modules/@acme/ui/withStyleContext/index.native.jsx", &marker("M_NATIVE_JSX")),
            ("node_modules/@acme/ui/withStyleContext/index.ios.jsx", &marker("M_IOS_JSX")),
            ("plain.jsx", &marker("M_PLAIN_JSX")),
            ("plain.web.jsx", &marker("M_WEB_JSX")),
            ("app/index.tsx", &route),
        ]);
        let built = try_build(&app).await.unwrap_or_else(|e| panic!("{specifier}: the build failed: {e}"));
        assert!(built.has("M_JSX_INDEX"), "{specifier}: the index.jsx of the package is not in the build");
        assert!(built.has("M_WEB_JSX") && !built.has("M_PLAIN_JSX"), "{specifier}: plain.web.jsx must win over plain.jsx");
        assert!(!built.has("M_NATIVE_JSX") && !built.has("M_IOS_JSX"), "{specifier}: a native file is in the build");
    }
}

#[tokio::test]
async fn an_import_that_only_a_native_file_satisfies_is_an_unresolved_import_that_says_so() {
    for native in ["app/Button.native.tsx", "app/Button.ios.tsx", "app/Button.android.ts"] {
        let app = app_with(&[("app/index.tsx", &page("../app/Button")), (native, &marker("M_NATIVE"))]);
        let error = build_error(&app).await;
        assert!(error.contains("app/index.tsx"), "{error}");
        assert!(error.contains("../app/Button"), "{error}");
        assert!(error.contains("only a native file exists") && error.contains(native), "{error}");
    }
    // A plain unresolved import names the importer and the specifier, and no native file.
    let app = app_with(&[("app/index.tsx", &page("./nope"))]);
    let error = build_error(&app).await;
    assert!(error.contains("app/index.tsx") && error.contains("./nope") && !error.contains("native"), "{error}");
}

// Packages.

/// A fake package in the app's `node_modules`: `package.json` text and files (name, marker).
fn package(name: &str, json: &str, files: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out = vec![(format!("node_modules/{name}/package.json"), json.to_string())];
    out.extend(files.iter().map(|(file, m)| (format!("node_modules/{name}/{file}"), marker(m))));
    out
}

async fn with_package(name: &str, json: &str, files: &[(&str, &str)]) -> Result<Built, BuildError> {
    let mut all = package(name, json, files);
    all.push(("app/index.tsx".into(), page(name)));
    let refs: Vec<(&str, &str)> = all.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect();
    try_build(&app_with(&refs)).await
}

/// The web conditions: `vxrn-web`, `browser`, `module`, `production` and `default`
/// (`vxrn/src/config/getBaseVitePlugins.ts` gives `vxrn-web` to Vite, whose client conditions are
/// `module`, `browser` and `production`), and never `react-native`. The resolver adds `import` or `require` by the
/// kind of the import.
#[tokio::test]
async fn the_export_conditions_of_the_web_are_chosen_and_react_native_is_not() {
    let files = [
        ("rn.js", "M_RN"),
        ("browser.js", "M_BROWSER"),
        ("import.js", "M_IMPORT"),
        ("default.js", "M_DEFAULT"),
        ("node.js", "M_NODE"),
        ("require.js", "M_REQUIRE"),
        ("module.js", "M_MODULE"),
        ("web.js", "M_VXRN"),
    ];
    let cases: &[(&str, &str)] = &[
        (r#"{"react-native": "./rn.js", "browser": "./browser.js", "import": "./import.js", "default": "./default.js"}"#, "M_BROWSER"),
        (r#"{"react-native": "./rn.js", "import": "./import.js", "default": "./default.js"}"#, "M_IMPORT"),
        (r#"{"react-native": "./rn.js", "default": "./default.js"}"#, "M_DEFAULT"),
        (r#"{"react-native": "./rn.js", "node": "./node.js", "require": "./require.js", "default": "./default.js"}"#, "M_DEFAULT"),
        (r#"{"react-native": "./rn.js", "module": "./module.js", "default": "./default.js"}"#, "M_MODULE"),
        (r#"{"react-native": "./rn.js", "vxrn-web": "./web.js", "default": "./default.js"}"#, "M_VXRN"),
        // A condition of a nested object, and a subpath.
        (r#"{".": {"react-native": "./rn.js", "browser": {"import": "./browser.js", "default": "./default.js"}}}"#, "M_BROWSER"),
    ];
    for (exports, expected) in cases {
        let json = format!("{{\"name\": \"fx-exports\", \"version\": \"1.0.0\", \"exports\": {exports}}}");
        let built = with_package("fx-exports", &json, &files).await.unwrap_or_else(|e| panic!("{exports}: {e}"));
        for (_, m) in &files {
            assert_eq!(built.has(m), m == expected, "{exports}: {m}");
        }
    }
    // A package that exports only for react-native cannot be used on the web.
    let json = r#"{"name": "fx-exports", "version": "1.0.0", "exports": {"react-native": "./rn.js"}}"#;
    let error = with_package("fx-exports", json, &files).await.map(|_| ()).unwrap_err().to_string();
    assert!(error.contains("app/index.tsx") && error.contains("fx-exports"), "{error}");
}

#[tokio::test]
async fn the_main_fields_are_browser_then_module_then_main() {
    let files = [("main.js", "M_MAIN"), ("module.js", "M_MODULE"), ("browser.js", "M_BROWSER"), ("rn.js", "M_RN")];
    for (fields, expected) in [
        (r#""main": "main.js", "module": "module.js", "browser": "browser.js", "react-native": "rn.js""#, "M_BROWSER"),
        (r#""main": "main.js", "module": "module.js", "react-native": "rn.js""#, "M_MODULE"),
        (r#""main": "main.js", "react-native": "rn.js""#, "M_MAIN"),
    ] {
        let json = format!("{{\"name\": \"fx-fields\", \"version\": \"1.0.0\", {fields}}}");
        let built = with_package("fx-fields", &json, &files).await.unwrap_or_else(|e| panic!("{fields}: {e}"));
        for (_, m) in &files {
            assert_eq!(built.has(m), *m == expected, "{fields}: {m}");
        }
    }
}

#[tokio::test]
async fn a_web_file_inside_a_package_wins_and_a_native_only_file_does_not_resolve() {
    // `index.web.js` beside `index.js`; the package's own import `./util` takes `util.web.js`.
    let mut all = package(
        "fx-web",
        r#"{"name": "fx-web", "version": "1.0.0"}"#,
        &[("index.js", "M_INDEX_PLAIN"), ("index.web.js", "M_INDEX_WEB"), ("util.js", "M_UTIL_PLAIN"), ("util.web.js", "M_UTIL_WEB")],
    );
    all.push(("node_modules/fx-web/index.web.js".into(), "import util from './util'\nexport default 'M_INDEX_WEB' + util\n".into()));
    all.push(("app/index.tsx".into(), page("fx-web")));
    let refs: Vec<(&str, &str)> = all.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect();
    let built = build(&app_with(&refs)).await;
    for (m, expected) in [("M_INDEX_WEB", true), ("M_UTIL_WEB", true), ("M_UTIL_PLAIN", false), ("M_INDEX_PLAIN", false)] {
        assert_eq!(built.has(m), expected, "{m}");
    }
    // A file of a package that only a native file satisfies.
    let mut all = package("fx-native", r#"{"name": "fx-native", "version": "1.0.0", "main": "index.js"}"#, &[("native.js", "M_N")]);
    all.push(("node_modules/fx-native/index.js".into(), "import x from './thing'\nexport default x\n".into()));
    all.push(("node_modules/fx-native/thing.native.js".into(), marker("M_NATIVE")));
    all.push(("app/index.tsx".into(), page("fx-native")));
    let refs: Vec<(&str, &str)> = all.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect();
    let error = build_error(&app_with(&refs)).await;
    assert!(error.contains("./thing") && error.contains("fx-native/index.js"), "{error}");
}

#[tokio::test]
async fn a_linked_package_resolves_to_its_real_path_outside_the_app() {
    let outside = ferrobase_testlog::private_tempdir();
    write(outside.path(), "linked/package.json", r#"{"name": "fx-linked", "version": "1.0.0", "main": "index.js"}"#);
    write(outside.path(), "linked/index.js", &marker("M_LINKED"));
    let app = app_with(&[
        ("app/index.tsx", &page("fx-linked")),
        ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./*"]}}}"#),
    ]);
    std::os::unix::fs::symlink(outside.path().join("linked"), app.path().join("node_modules/fx-linked")).unwrap();
    assert!(build(&app).await.has("M_LINKED"));
}

/// A library's own rules, whatever its place: an unresolvable optional `require` in a `try`, and an
/// import of a name that its sibling does not export, are not errors. The same code in a file of the
/// app is an error.
const LIBRARY_FILES: [(&str, &str); 4] = [
    ("package.json", r#"{"name": "fx-lib", "version": "1.0.0", "main": "index.js"}"#),
    (
        "index.js",
        "import { notThere } from './other.js'\nimport optional from './optional.cjs'\nexport default [typeof notThere, optional, 'M_LIB'].join()\n",
    ),
    ("other.js", "export const here = 1\n"),
    ("optional.cjs", "let found = 'none'\ntry { found = require('optional-native') } catch (e) {}\nmodule.exports = found\n"),
];

#[tokio::test]
async fn a_linked_package_outside_the_app_and_a_package_in_node_modules_get_the_library_rules() {
    let outside = ferrobase_testlog::private_tempdir();
    for (name, source) in LIBRARY_FILES {
        write(outside.path(), &format!("linked/{name}"), source);
    }
    let linked = app_with(&[("app/index.tsx", &page("fx-lib"))]);
    std::os::unix::fs::symlink(outside.path().join("linked"), linked.path().join("node_modules/fx-lib")).unwrap();
    assert!(build(&linked).await.has("M_LIB"), "a linked package");

    let installed = app_with(&[("app/index.tsx", &page("fx-lib"))]);
    for (name, source) in LIBRARY_FILES {
        write(installed.path(), &format!("node_modules/fx-lib/{name}"), source);
    }
    assert!(build(&installed).await.has("M_LIB"), "a package in node_modules");
}

#[tokio::test]
async fn the_same_code_in_a_file_of_the_app_is_an_error() {
    let app = app_with(&[
        ("app/index.tsx", &page("../lib/optional")),
        ("lib/optional.ts", "import optional from 'optional-native'\nexport default optional\n"),
    ]);
    let error = build_error(&app).await;
    assert!(error.contains("optional-native") && error.contains("optional.ts"), "{error}");
}

// tsconfig.

const TSCONFIG_ALIAS: &str = r#"{
    // comments and trailing commas are valid in a tsconfig
    "compilerOptions": {
        /* a block comment */
        "baseUrl": ".",
        "paths": {
            "~/*": ["./*"],
            "@thing": ["./lib/thing.ts"],
            "@multi/*": ["./first/*", "./second/*"],
        },
    },
}
"#;

#[tokio::test]
async fn paths_with_a_wildcard_an_exact_alias_and_several_targets_resolve_and_the_json_may_have_comments() {
    let lib = [
        ("tsconfig.json", TSCONFIG_ALIAS),
        ("lib/thing.ts", "export default 'M_THING'\n"),
        ("lib/other.tsx", "export default 'M_OTHER'\n"),
    ];
    for (specifier, expected) in [("~/lib/other", "M_OTHER"), ("@thing", "M_THING"), ("~/lib/thing", "M_THING")] {
        let mut files = vec![("app/index.tsx", page(specifier))];
        files.extend(lib.iter().map(|(n, s)| (*n, (*s).to_string())));
        let refs: Vec<(&str, &str)> = files.iter().map(|(n, s)| (*n, s.as_str())).collect();
        let built = build(&app_with(&refs)).await;
        assert!(built.has(expected), "{specifier}");
    }
    // Several targets: the first that has the file; the second when the first has not.
    for (files, expected, other) in [
        (vec![("first/x.ts", "M_FIRST"), ("second/x.ts", "M_SECOND")], "M_FIRST", "M_SECOND"),
        (vec![("second/x.ts", "M_SECOND")], "M_SECOND", "M_FIRST"),
    ] {
        let mut all = vec![("app/index.tsx".to_string(), page("@multi/x")), ("tsconfig.json".to_string(), TSCONFIG_ALIAS.to_string())];
        all.extend(files.iter().map(|(n, m)| ((*n).to_string(), format!("export default '{m}'\n"))));
        let refs: Vec<(&str, &str)> = all.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect();
        let built = build(&app_with(&refs)).await;
        assert!(built.has(expected) && !built.has(other), "{files:?}");
    }
}

#[tokio::test]
async fn base_url_alone_resolves_a_bare_import() {
    let app = app_with(&[
        ("app/index.tsx", &page("lib/thing")),
        ("lib/thing.ts", "export default 'M_THING'\n"),
        ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": "."}}"#),
    ]);
    assert!(build(&app).await.has("M_THING"));
}

#[tokio::test]
async fn extends_of_a_file_in_the_app_and_of_a_package_tsconfig_bring_their_paths() {
    // A relative base file with the paths.
    let base = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./src/*"]}}}"#;
    let app = app_with(&[
        ("app/index.tsx", &page("~/thing")),
        ("src/thing.ts", "export default 'M_THING'\n"),
        ("config/base.json", base),
        ("tsconfig.json", r#"{"extends": "./config/base.json", "compilerOptions": {"strict": true}}"#),
    ]);
    // `baseUrl` and `paths` are relative to the file that sets them: `config/`.
    let error = build_error(&app).await;
    assert!(error.contains("~/thing") && error.contains("config/src/thing"), "{error}");
    write(app.path(), "config/src/thing.ts", "export default 'M_CONFIG_THING'\n");
    assert!(build(&app).await.has("M_CONFIG_THING"));

    // A package tsconfig: paths of the package, found through the app's node_modules.
    let app = app_with(&[
        ("app/index.tsx", &page("#/thing")),
        ("node_modules/@fx/tsconfig/tsconfig.json", r##"{"compilerOptions": {"paths": {"#/*": ["./src/*"]}}}"##),
        ("node_modules/@fx/tsconfig/src/thing.ts", "export default 'M_PACKAGE_THING'\n"),
        ("node_modules/@fx/tsconfig/package.json", r#"{"name": "@fx/tsconfig", "version": "1.0.0"}"#),
        ("tsconfig.json", r#"{"extends": "@fx/tsconfig/tsconfig.json"}"#),
    ]);
    assert!(build(&app).await.has("M_PACKAGE_THING"));
    // And the app's own paths with a package config that has none.
    let app = app_with(&[
        ("app/index.tsx", &page("~/thing")),
        ("src/thing.ts", "export default 'M_THING'\n"),
        ("node_modules/@fx/tsconfig/tsconfig.json", r#"{"compilerOptions": {"jsx": "react-jsx"}}"#),
        ("node_modules/@fx/tsconfig/package.json", r#"{"name": "@fx/tsconfig", "version": "1.0.0"}"#),
        (
            "tsconfig.json",
            r#"{"extends": "@fx/tsconfig/tsconfig.json", "compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./src/*"]}}}"#,
        ),
    ]);
    assert!(build(&app).await.has("M_THING"));
}

#[tokio::test]
async fn a_missing_tsconfig_is_fine_and_an_alias_then_does_not_resolve() {
    let app = app_with(&[("app/index.tsx", &page("../lib/thing")), ("lib/thing.ts", "export default 'M_THING'\n")]);
    assert!(build(&app).await.has("M_THING"));
    let app = app_with(&[("app/index.tsx", &page("~/lib/thing")), ("lib/thing.ts", "export default 'M_THING'\n")]);
    let error = build_error(&app).await;
    assert!(error.contains("app/index.tsx") && error.contains("~/lib/thing") && !error.contains("alias"), "{error}");
}

#[tokio::test]
async fn a_tsconfig_that_does_not_parse_is_an_error_with_the_file_and_the_position() {
    let app = app_with(&[("app/index.tsx", &page("./x")), ("tsconfig.json", "{\n  \"compilerOptions\": {\n    \"paths\": oops\n  }\n}\n")]);
    let error = build_error(&app).await;
    assert!(error.contains("tsconfig.json") && error.contains("line 3"), "{error}");
    // The file of an extended config is named, not the app's.
    let app = app_with(&[
        ("app/index.tsx", &page("./x")),
        ("base.json", "{ \"compilerOptions\": \n"),
        ("tsconfig.json", r#"{"extends": "./base.json"}"#),
    ]);
    let error = build_error(&app).await;
    assert!(error.contains("base.json") && error.contains("line"), "{error}");
}

#[tokio::test]
async fn an_alias_that_points_outside_the_app_is_an_error_that_names_the_alias_and_the_target() {
    for paths in [
        r#""@shared/*": ["../shared/*"]"#,
        r#""@shared": ["../shared/index.ts"]"#,
        r#""@ok": ["./ok.ts"], "@shared/*": ["./a/*", "../../elsewhere/*"]"#,
    ] {
        let tsconfig = format!("{{\"compilerOptions\": {{\"baseUrl\": \".\", \"paths\": {{{paths}}}}}}}");
        let app = app_with(&[("app/index.tsx", &page("./x")), ("app/x.ts", "export default 1\n"), ("tsconfig.json", &tsconfig)]);
        let error = build_error(&app).await;
        assert!(
            error.contains("@shared")
                && error.contains("outside the app")
                && (error.contains("../shared") || error.contains("../../elsewhere")),
            "{paths}: {error}"
        );
    }
    // A base URL outside the app is the same error.
    let app = app_with(&[
        ("app/index.tsx", &page("./x")),
        ("app/x.ts", "export default 1\n"),
        ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".."}}"#),
    ]);
    let error = build_error(&app).await;
    assert!(error.contains("baseUrl") && error.contains("outside the app"), "{error}");
    // A target in the app's node_modules (a link to a package elsewhere) is inside the app.
    let outside = ferrobase_testlog::private_tempdir();
    write(outside.path(), "pkg/index.ts", &marker("M_LINKED_TARGET"));
    // A linked package is a package: it has a `package.json` with a name.
    write(outside.path(), "pkg/package.json", r#"{"name": "fx-link"}"#);
    let app = app_with(&[
        ("app/index.tsx", &page("@linked")),
        ("tsconfig.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"@linked": ["./node_modules/fx-link/index.ts"]}}}"#),
    ]);
    std::os::unix::fs::symlink(outside.path().join("pkg"), app.path().join("node_modules/fx-link")).unwrap();
    assert!(build(&app).await.has("M_LINKED_TARGET"));
}

#[tokio::test]
async fn an_unresolved_alias_names_the_importer_the_alias_and_the_paths_that_were_tried() {
    let app = app_with(&[("app/index.tsx", &page("@multi/missing")), ("tsconfig.json", TSCONFIG_ALIAS)]);
    let error = build_error(&app).await;
    for part in ["app/index.tsx", "@multi/missing", "@multi/*", "first/missing", "second/missing"] {
        assert!(error.contains(part), "{part}: {error}");
    }
    let app = app_with(&[("app/index.tsx", &page("@thing")), ("tsconfig.json", TSCONFIG_ALIAS)]);
    let error = build_error(&app).await;
    assert!(error.contains("app/index.tsx") && error.contains("\"@thing\"") && error.contains("lib/thing.ts"), "{error}");
    // The tried paths are relative to the app: no path of this machine.
    assert!(!error.contains(&app.path().to_string_lossy().into_owned()), "{error}");
}

#[tokio::test]
async fn a_native_only_file_behind_an_alias_is_named_too() {
    let app = app_with(&[
        ("app/index.tsx", &page("~/lib/thing")),
        ("lib/thing.native.ts", "export default 'M_NATIVE'\n"),
        ("tsconfig.json", TSCONFIG_ALIAS),
    ]);
    let error = build_error(&app).await;
    assert!(error.contains("only a native file exists") && error.contains("lib/thing.native.ts") && error.contains("~/*"), "{error}");
}

// The server bundle and the schema bundle keep their own rules.

#[tokio::test]
async fn a_tsconfig_alias_does_not_let_a_schema_import_outside_its_allow_list() {
    let app = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(app.path().join("node_modules/@ferrobase")).unwrap();
    std::os::unix::fs::symlink(repo().join("client"), app.path().join("node_modules/@ferrobase/client")).unwrap();
    write(app.path(), "tsconfig.json", TSCONFIG_ALIAS);
    write(app.path(), "lib/thing.ts", "export const thing = 'M_THING'\n");
    write(app.path(), "first/x.ts", "export const x = 'M_X'\n");
    for specifier in ["~/lib/thing", "@thing", "@multi/x", "../../lib/thing"] {
        let schema = format!(
            "import {{ collection, defineSchema, text }} from '@ferrobase/client/schema'\nimport * as thing from '{specifier}'\nexport default defineSchema({{ things: collection({{ fields: {{ name: text() }} }}) }})\nvoid thing\n"
        );
        write(app.path(), "packages/notes/schema.ts", &schema);
        let error = format!("{:#}", ferrobase_build::build_schema_bundle(app.path(), "notes").await.unwrap_err());
        assert!(error.contains("a schema may import only the schema builder"), "{specifier}: {error}");
    }
}

// The example.

/// The number of times that `needle` is in the files.
fn count(files: &[(String, String)], needle: &str) -> usize {
    files.iter().map(|(_, code)| code.matches(needle).count()).sum()
}

/// The map of the imports between the example's packages, as the binary reads it: `notes` publishes the `exports` of its
/// `package.json`, and `drive` requires `notes` (its server code imports `@ferrobase-example/notes/lib/emoji/normalize`).
fn example_imports() -> ferrobase_build::PackageImports {
    let packages = repo().join("example/packages");
    let notes_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(packages.join("notes/package.json")).unwrap()).unwrap();
    let package = |name: &str, npm: Option<&str>, exports, required: &[&str]| ferrobase_build::ImportingPackage {
        name: name.to_string(),
        npm: npm.map(str::to_string),
        dir: packages.join(name).canonicalize().unwrap(),
        schema: None,
        exports,
        required_peers: required.iter().map(|peer| (*peer).to_string()).collect(),
        optional_peers: Vec::new(),
        peer_sources: Default::default(),
        client_only: Vec::new(),
    };
    let notes_exports = ferrobase_build::parse_exports(&notes_json["exports"]).unwrap();
    let notes = package("notes", notes_json["name"].as_str(), notes_exports, &[]);
    let drive = package("drive", None, ferrobase_build::PackageExports::default(), &["notes"]);
    ferrobase_build::PackageImports::new(vec![notes, drive], Default::default(), Vec::new()).unwrap()
}

/// The bundle of the example must hold one copy of `@tanstack/db` and one of React: a second copy breaks
/// collections and hooks. The example's `tsconfig.json` maps `@tanstack/db` to its `node_modules` directory: without it,
/// the example's `tsc --noEmit` sees two declarations of its types and fails (G47). The bundle has one copy because
/// the alias resolves as a bare import; that alias shape has its own test,
/// `client_imports::a_tsconfig_alias_to_a_package_directory_gives_the_file_of_a_bare_import`. With
/// React Compiler on, the bundle also holds React's `react/compiler-runtime`, which names React's internals
/// one more time, and the compiled code uses the memo cache sentinel; the build with the compiler off has
/// React and React DOM alone.
#[tokio::test]
async fn the_example_bundle_has_one_copy_of_tanstack_db_and_of_react() {
    use ferrobase_build::ReactCompiler;
    for (react_compiler, internals) in [(ReactCompiler::Off, 3), (ReactCompiler::FromApp, 4)] {
        let out = ferrobase_testlog::private_tempdir();
        let watch = ferrobase_build::CompileWatch::default().with_package_imports(example_imports());
        let options = ferrobase_build::BuildOptions { minify: true, react_compiler, watch, ..Default::default() };
        let output = ferrobase_build::build_web(&repo().join("example"), out.path(), &options).await.unwrap();
        assert_eq!(output.react_compiler.compiled_files > 0, react_compiler == ReactCompiler::FromApp, "{:?}", output.react_compiler);
        let files = read_all(out.path());
        // Strings that one copy of each package has once (`@tanstack/db`), and strings that React and
        // React DOM (and React's compiler runtime) have in a known number between them: a second copy adds one
        // to each.
        for (needle, expected) in [
            ("tanstack.com/db/latest/docs/errors", 1),
            ("tanstack-db.sync-receipt.accepted", 1),
            ("tanstack_db_parent_context", 1),
            ("__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE", internals),
            ("react.activity", 2),
            // The offline queue of the web build is on IndexedDB: no SQLite queue and no op-sqlite (native.rs,
            // `the_example_queue_is_on_sqlite_on_native`).
            ("op-sqlite gave a value of type", 0),
            ("Base module not found", 0),
        ] {
            assert_eq!(count(&files, needle), expected, "{needle} ({react_compiler:?})");
        }
        if react_compiler == ReactCompiler::Off {
            assert_eq!(count(&files, "react.memo_cache_sentinel"), 1);
        }
        let root = repo().join("example").to_string_lossy().into_owned();
        assert!(files.iter().all(|(name, code)| !code.contains(&root) && !name.contains("node_modules")), "no path of this machine");
    }
}

/// The resolver of the pinned Rolldown always loads project references, so a referenced project's
/// `paths` apply (as TypeScript does for a solution config), and they are checked like the app's own.
#[tokio::test]
async fn the_paths_of_a_referenced_project_apply_and_are_checked_too() {
    let solution = r#"{"files": [], "references": [{"path": "./tsconfig.app.json"}]}"#;
    let app = app_with(&[
        ("app/index.tsx", &page("~/thing")),
        ("src/thing.ts", "export default 'M_THING'\n"),
        ("tsconfig.json", solution),
        ("tsconfig.app.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./src/*"]}}}"#),
    ]);
    assert!(build(&app).await.has("M_THING"));
    let app = app_with(&[
        ("app/index.tsx", &page("./x")),
        ("app/x.ts", "export default 1\n"),
        ("tsconfig.json", solution),
        ("tsconfig.app.json", r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["../src/*"]}}}"#),
    ]);
    let error = build_error(&app).await;
    assert!(error.contains("~/*") && error.contains("outside the app"), "{error}");
}

#[tokio::test]
async fn an_extended_tsconfig_outside_the_app_with_a_base_url_is_an_error_that_names_that_file() {
    let outside = ferrobase_testlog::private_tempdir();
    write(outside.path(), "tsconfig.base.json", r#"{"compilerOptions": {"baseUrl": "."}}"#);
    let extends = format!("{{\"extends\": \"{}\"}}", outside.path().join("tsconfig.base.json").display());
    let app = app_with(&[("app/index.tsx", &page("./x")), ("app/x.ts", "export default 1\n"), ("tsconfig.json", &extends)]);
    let error = build_error(&app).await;
    assert!(error.contains("tsconfig.base.json") && !error.contains("the tsconfig tsconfig.json"), "{error}");
    assert!(error.contains("baseUrl") && error.contains("outside the app") && error.contains("app's own tsconfig"), "{error}");
}

#[tokio::test]
async fn an_extended_tsconfig_outside_the_app_with_no_paths_or_base_url_works() {
    let outside = ferrobase_testlog::private_tempdir();
    write(outside.path(), "tsconfig.base.json", r#"{"compilerOptions": {"strict": true}}"#);
    let extends = format!("{{\"extends\": \"{}\"}}", outside.path().join("tsconfig.base.json").display());
    let app =
        app_with(&[("app/index.tsx", &page("../lib/thing")), ("lib/thing.ts", "export default 'M_THING'\n"), ("tsconfig.json", &extends)]);
    assert!(build(&app).await.has("M_THING"));
}

#[tokio::test]
async fn a_paths_target_that_climbs_out_through_node_modules_is_refused() {
    let tsconfig = r#"{"compilerOptions": {"baseUrl": ".", "paths": {"@out": ["./node_modules/../../outside"]}}}"#;
    let app = app_with(&[("app/index.tsx", &page("./x")), ("app/x.ts", "export default 1\n"), ("tsconfig.json", tsconfig)]);
    let error = build_error(&app).await;
    assert!(error.contains("@out") && error.contains("outside the app"), "{error}");
}

/// A file beside the app's directory, which no import of the app may bundle. It is removed when the guard drops.
struct Outside(PathBuf);

impl Outside {
    fn beside(app: &tempfile::TempDir, name: &str, text: &str) -> Self {
        let path = app.path().parent().unwrap().join(format!("{name}-{}.ts", std::process::id()));
        std::fs::write(&path, text).unwrap();
        Self(path)
    }

    fn file_name(&self) -> String {
        self.0.file_name().unwrap().to_string_lossy().into_owned()
    }
}

impl Drop for Outside {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn an_alias_import_that_climbs_out_of_the_app_is_refused_with_a_prefix_key_and_with_a_star_key() {
    for (paths, specifier_of) in [(r#""@/*": ["./src/*"]"#, "@/../../"), (r#""*": ["./src/*"]"#, "sub/../../../")] {
        let tsconfig = format!("{{\"compilerOptions\": {{\"baseUrl\": \".\", \"paths\": {{{paths}}}}}}}");
        let app = app_with(&[("tsconfig.json", &tsconfig), ("src/ok.ts", &marker("M_OK")), ("src/sub/x.ts", &marker("M_SUB"))]);
        let outside = Outside::beside(&app, "secrets", &marker("M_OUTSIDE_SECRET"));
        write(app.path(), "app/index.tsx", &page(&format!("{specifier_of}{}", outside.file_name())));
        let error = build_error(&app).await;
        assert!(error.contains("secrets-") && error.contains("outside"), "{paths}: {error}");
    }
}

#[tokio::test]
async fn an_alias_import_of_a_dot_directory_of_node_modules_is_refused_and_normal_aliases_and_packages_work() {
    let tsconfig = r##"{"compilerOptions": {"baseUrl": ".", "paths": {"cache/*": ["./node_modules/.cache/*"], "#/*": ["./src/*"]}}}"##;
    let app = app_with(&[
        ("tsconfig.json", tsconfig),
        ("node_modules/.cache/stolen.ts", &marker("M_CACHE")),
        ("app/index.tsx", &page("cache/stolen")),
    ]);
    let error = build_error(&app).await;
    assert!(error.contains("node_modules/.cache/stolen.ts"), "{error}");
    // A normal alias, a package by its name, and a package that has a `..` in no part of the import.
    let app = app_with(&[
        ("tsconfig.json", tsconfig),
        ("src/util.ts", &marker("M_UTIL")),
        ("node_modules/fx-pkg/package.json", r#"{"name": "fx-pkg", "main": "index.js"}"#),
        ("node_modules/fx-pkg/index.js", &marker("M_PKG")),
        ("app/index.tsx", "import a from '#/util'\nimport b from 'fx-pkg'\nexport default function P() { return String(a) + String(b) }\n"),
    ]);
    let built = build(&app).await;
    assert!(built.has("M_UTIL") && built.has("M_PKG"));
}

#[tokio::test]
async fn a_bare_specifier_with_a_dot_dot_part_gets_no_exception_for_a_directory_that_is_no_package() {
    let app = app_with(&[
        ("node_modules/.cache/stolen.js", &marker("M_CACHE")),
        ("node_modules/fx-pkg/package.json", r#"{"name": "fx-pkg"}"#),
        ("app/index.tsx", &page("fx-pkg/../.cache/stolen.js")),
    ]);
    // Either the resolver refuses the climb or the read rule does: the file is never bundled.
    match try_build(&app).await {
        Ok(built) => assert!(!built.has("M_CACHE")),
        Err(error) => assert!(!error.to_string().is_empty()),
    }
}
