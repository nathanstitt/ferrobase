//! G79: on the web, a `require()` takes the `require` condition of a package `exports` map and an import takes
//! `import`, as in Vite and Metro. The fixture has a dual package, `@babel/runtime`'s array shape for a helper, a
//! package with only `import`, and a CommonJS library that `require`s them (react-native-reanimated-table's shape).
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-require-condition").canonicalize().unwrap()
}

/// `resolved` relative to the fixture, with `/`.
fn relative(resolved: Result<PathBuf, String>) -> String {
    let fixture = fixture();
    resolved.unwrap().strip_prefix(&fixture).unwrap().to_string_lossy().replace('\\', "/")
}

const CJS: &str = "node_modules/fx-lib/lib/commonjs/rows.js";
const ESM: &str = "node_modules/fx-lib/esm/index.mjs";
const HELPER: &str = "@babel/runtime/helpers/interopRequireDefault";

#[test]
fn a_require_on_the_web_takes_the_require_condition() {
    let app = fixture();
    let require = |specifier: &str| ferrobase_build::web_require_for_tests(&app, &app.join(CJS), specifier);
    assert_eq!(relative(require("fx-dual")), "node_modules/fx-dual/cjs.cjs");
    assert_eq!(relative(require(HELPER)), "node_modules/@babel/runtime/helpers/interopRequireDefault.js");
    let refused = require("fx-import-only");
    assert!(refused.is_err(), "a package with only `import` does not resolve from a require(): {refused:?}");
}

#[test]
fn an_import_on_the_web_takes_the_import_condition() {
    let app = fixture();
    let import = |specifier: &str| ferrobase_build::web_resolve_for_tests(&app, &app.join(ESM), specifier);
    assert_eq!(relative(import("fx-dual")), "node_modules/fx-dual/esm.mjs");
    assert_eq!(relative(import(HELPER)), "node_modules/@babel/runtime/helpers/esm/interopRequireDefault.js");
    assert_eq!(relative(import("fx-import-only")), "node_modules/fx-import-only/esm.mjs");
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

/// The text of every `.js` file below `dir`.
fn js_text(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            text.push_str(&js_text(&path));
        } else if path.extension().is_some_and(|ext| ext == "js") {
            text.push_str(&std::fs::read_to_string(path).unwrap());
        }
    }
    text
}

/// The TinyCld repro shape: an app page imports a CommonJS library that calls the result of
/// `require('@babel/runtime/helpers/interopRequireDefault')`. The web build must put the CommonJS helper (a function)
/// in the bundle, not the ES module file (a namespace object, so the call throws `is not a function`).
#[tokio::test]
async fn the_web_build_gives_a_commonjs_library_the_commonjs_helper() {
    let app = ferrobase_testlog::private_tempdir();
    copy_tree(&fixture().join("node_modules"), &app.path().join("node_modules"));
    let write = |relative: &str, text: &str| {
        let file = app.path().join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("package.json", "{\"name\": \"tiny\"}");
    write("node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write("node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    write("app/index.tsx", "import { rows } from 'fx-lib'\nexport default function Page() { return rows }\n");
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    let js = js_text(out.path());
    assert!(js.contains("MARKER_INTEROP_CJS") && js.contains("MARKER_DUAL_CJS"), "the CommonJS files are in the bundle");
    assert!(!js.contains("MARKER_INTEROP_ESM") && !js.contains("MARKER_DUAL_ESM"), "no ES module file is in the bundle");
}
