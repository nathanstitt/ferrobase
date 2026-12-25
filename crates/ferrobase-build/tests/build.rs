//! The web build on small apps: warnings and errors of imports, and the guard of the server directory.
use std::path::Path;

/// A web app with no real dependency: a stand-in `one` package gives the two names that the entry imports.
fn tiny_web_app(index: &str) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    write_tiny_web_app(dir.path(), index);
    dir
}

/// The files of [`tiny_web_app`] in the directory `dir`.
fn write_tiny_web_app(dir: &Path, index: &str) {
    let write = |relative: &str, text: &str| {
        let file = dir.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("package.json", "{\"name\": \"tiny\"}");
    write("node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write("node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    // A third-party package that imports a name its own file does not export, as some do behind a platform check.
    write("node_modules/thirdparty/package.json", "{\"name\": \"thirdparty\", \"main\": \"index.js\"}");
    write("node_modules/thirdparty/index.js", "import { notThere } from './other.js'\nexport const value = typeof notThere\n");
    write("node_modules/thirdparty/other.js", "export const here = 1\n");
    write("lib/names.ts", "export const known = 1\n");
    write("app/index.tsx", index);
}

#[tokio::test]
async fn a_missing_export_inside_a_dependency_is_a_warning() {
    let app = tiny_web_app("import { value } from 'thirdparty'\nexport default function Page() { return value }\n");
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    assert!(output.warnings.iter().any(|w| w.code == "missing_export" && w.message.contains("notThere")), "{:?}", output.warnings);
    assert!(out.path().join("index.html").is_file());
}

#[tokio::test]
async fn a_missing_export_or_an_unresolved_import_in_app_code_is_an_error_that_names_the_file() {
    let cases = [
        ("import { unknown } from '../lib/names'\nexport default function Page() { return unknown }\n", "unknown"),
        ("import missing from 'no-such-pkg'\nexport default function Page() { return missing }\n", "no-such-pkg"),
        ("import missing from './no-such-file'\nexport default function Page() { return missing }\n", "no-such-file"),
    ];
    for (index, needle) in cases {
        let app = tiny_web_app(index);
        let out = ferrobase_testlog::private_tempdir();
        let error = format!(
            "{:#}",
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err()
        );
        assert!(error.contains("index.tsx") && error.contains(needle), "{error}");
    }
}

/// Plan nb-nb5 (R1): the web build has no `exports` fallback. The package of the native fallback test
/// (`native::an_exports_miss_falls_back_to_the_main_fields_on_native`, `fx-fb-root`), whose `exports` give no file
/// for the web conditions, stops the web build with the import's file and name; its main fields are not used.
#[tokio::test]
async fn an_exports_miss_fails_the_web_build() {
    let app = tiny_web_app("import { m } from 'fx-fb-root'\nexport default function Page() { return m }\n");
    write_file(
        app.path(),
        "node_modules/fx-fb-root/package.json",
        "{\"name\": \"fx-fb-root\", \"main\": \"./main.js\", \"react-native\": \"./rn.js\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}}",
    );
    for (file, suffix) in [("main.js", "MAIN"), ("rn.js", "RN"), ("exp.js", "EXP")] {
        write_file(app.path(), &format!("node_modules/fx-fb-root/{file}"), &format!("export const m = 'MARKER_FXFBROOT_{suffix}'\n"));
    }
    let out = ferrobase_testlog::private_tempdir();
    let result =
        ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() }).await;
    let error = match result {
        Ok(output) => panic!("the web build passed: {:?}", output.warnings),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("index.tsx") && error.contains("fx-fb-root"), "{error}");
    assert!(!out.path().join("index.html").exists(), "the web build wrote its output");
}

// The web guard (spec 5.1): a web module must not import a file under the canonical `<app>/packages/<name>/server/` or `ferrobase:server`.

const SERVER_SECRET: &str = "export const secret = 'MARKER_SERVER_ONLY'\n";

fn write_file(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// The starts of the package `notes`, with the `server` of its compiled manifest.
fn notes_starts(server: &str) -> ferrobase_build::ServerEntries {
    ferrobase_build::ServerEntries::from([("notes".to_string(), ferrobase_build::ServerStart::of(Some(server), None))])
}

/// The web build of `app` fails with `ServerCodeImported`; gives the importer and the import, and asserts that the
/// server marker is in no output file.
async fn refused_web_build(app: &Path) -> (String, String) {
    refused_web_build_with(app, ferrobase_build::ServerEntries::new()).await
}

/// As `refused_web_build`, with the `server` of each compiled manifest.
async fn refused_web_build_with(app: &Path, server_entries: ferrobase_build::ServerEntries) -> (String, String) {
    let out = ferrobase_testlog::private_tempdir();
    let watch = ferrobase_build::CompileWatch::default().with_server_entries(server_entries);
    let options = ferrobase_build::BuildOptions { minify: false, watch, ..Default::default() };
    let result = ferrobase_build::build_web(app, out.path(), &options).await;
    let Err(error) = result else { panic!("the web build must refuse the import of server code") };
    assert_eq!(error.code(), "server_code_imported", "{error}");
    for entry in walkdir::WalkDir::new(out.path()).into_iter().map(Result::unwrap).filter(|e| e.file_type().is_file()) {
        let text = std::fs::read(entry.path()).unwrap();
        assert!(!String::from_utf8_lossy(&text).contains("MARKER_SERVER_ONLY"), "{}", entry.path().display());
    }
    match error {
        ferrobase_build::BuildError::ServerCodeImported { importer, import, .. } => (importer, import),
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn a_web_module_that_imports_a_file_of_the_server_directory_is_refused() {
    let imports = ["../packages/notes/server/lib/secret", "../packages/notes/server/index", "ferrobase:server"];
    for import in imports {
        let app =
            tiny_web_app(&format!("import * as server from '{import}'\nexport default function Page() {{ return String(server) }}\n"));
        write_file(app.path(), "packages/notes/server/index.ts", "export * from './lib/secret'\n");
        write_file(app.path(), "packages/notes/server/lib/secret.ts", SERVER_SECRET);
        assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), import.to_string()), "{import}");
    }
    // A file of the app outside `server/` is no server code, also with `server` in its name.
    let app = tiny_web_app("import { known } from '../lib/server'\nexport default function Page() { return known }\n");
    write_file(app.path(), "lib/server.ts", "export const known = 1\n");
    write_file(app.path(), "packages/notes/server/lib/secret.ts", SERVER_SECRET);
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
}

/// The seed of a package is server code: a web module that imports it, or a file that it imports, is refused.
#[tokio::test]
async fn a_web_module_that_imports_the_seed_of_a_package_is_refused() {
    let app = tiny_web_app("import { secret } from '../packages/notes/seed'\nexport default function Page() { return secret }\n");
    write_file(app.path(), "packages/notes/seed.ts", "import { secret } from './lib/secret'\nexport { secret }\n");
    write_file(app.path(), "packages/notes/lib/secret.ts", SERVER_SECRET);
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../packages/notes/seed".to_string()));

    let app = tiny_web_app("import { secret } from '../packages/notes/lib/secret'\nexport default function Page() { return secret }\n");
    write_file(app.path(), "packages/notes/seed.ts", "import { secret } from './lib/secret'\nexport { secret }\n");
    write_file(app.path(), "packages/notes/lib/secret.ts", SERVER_SECRET);
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../packages/notes/lib/secret".to_string()));

    // The twin: a file of the app that is named `seed` and belongs to no package is no server code.
    let app = tiny_web_app("import { known } from '../lib/seed'\nexport default function Page() { return known }\n");
    write_file(app.path(), "lib/seed.ts", "export const known = 1\n");
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
}

/// A manifest `seed` at another path is server code too, and so is what it imports; the default `seed.ts` is then no seed.
#[tokio::test]
async fn a_web_module_that_imports_a_seed_at_a_custom_path_is_refused() {
    let starts =
        ferrobase_build::ServerEntries::from([("notes".to_string(), ferrobase_build::ServerStart::of(None, Some("lib/start-seed.ts")))]);
    for import in ["../packages/notes/lib/start-seed", "../packages/notes/lib/secret"] {
        let app =
            tiny_web_app(&format!("import * as server from '{import}'\nexport default function Page() {{ return String(server) }}\n"));
        write_file(app.path(), "packages/notes/lib/start-seed.ts", "import { secret } from './secret'\nexport default secret\n");
        write_file(app.path(), "packages/notes/lib/secret.ts", SERVER_SECRET);
        assert_eq!(refused_web_build_with(app.path(), starts.clone()).await, ("app/index.tsx".to_string(), import.to_string()), "{import}");
    }
    // The twin: a file that the seed does not import is client code.
    let app = tiny_web_app("import { known } from '../packages/notes/lib/client'\nexport default function Page() { return known }\n");
    write_file(app.path(), "packages/notes/lib/start-seed.ts", "import { secret } from './secret'\nexport default secret\n");
    write_file(app.path(), "packages/notes/lib/secret.ts", SERVER_SECRET);
    write_file(app.path(), "packages/notes/lib/client.ts", "export const known = 1\n");
    let out = ferrobase_testlog::private_tempdir();
    let watch = ferrobase_build::CompileWatch::default().with_server_entries(starts);
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, watch, ..Default::default() })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_web_module_that_imports_a_file_of_the_server_directory_through_a_symlink_is_refused() {
    // A link to a file of `server/`, and a link to the directory: the guard judges the canonical path.
    let app = tiny_web_app("import { secret } from '../lib/alias'\nexport default function Page() { return secret }\n");
    write_file(app.path(), "packages/notes/server/lib/secret.ts", SERVER_SECRET);
    std::os::unix::fs::symlink(app.path().join("packages/notes/server/lib/secret.ts"), app.path().join("lib/alias.ts")).unwrap();
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../lib/alias".to_string()));

    let app = tiny_web_app("import { secret } from '../lib/linked/lib/secret'\nexport default function Page() { return secret }\n");
    write_file(app.path(), "packages/notes/server/lib/secret.ts", SERVER_SECRET);
    std::os::unix::fs::symlink(app.path().join("packages/notes/server"), app.path().join("lib/linked")).unwrap();
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../lib/linked/lib/secret".to_string()));

    // `server/` itself a link to a directory outside the app: its real files are server code.
    let outside = ferrobase_testlog::private_tempdir();
    write_file(outside.path(), "lib/secret.ts", SERVER_SECRET);
    let app =
        tiny_web_app("import { secret } from '../packages/notes/server/lib/secret'\nexport default function Page() { return secret }\n");
    std::fs::create_dir_all(app.path().join("packages/notes")).unwrap();
    std::os::unix::fs::symlink(outside.path(), app.path().join("packages/notes/server")).unwrap();
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../packages/notes/server/lib/secret".to_string()));
}

/// The guard covers the server module graph of a package: its entry (the `server` of the manifest, any file of the
/// package) and each file of the package that the entry imports, not only `packages/<p>/server/`. A file of the package
/// outside that graph is no server code.
#[tokio::test]
async fn a_web_module_that_imports_a_file_of_the_server_graph_outside_the_server_directory_is_refused() {
    let manifest = "export default { server: 'src/main.ts' }\n";
    let main = "import { secret } from './lib/secret'\nexport const server = secret\n";
    for import in ["../packages/notes/src/main", "../packages/notes/src/lib/secret"] {
        let app =
            tiny_web_app(&format!("import * as server from '{import}'\nexport default function Page() {{ return String(server) }}\n"));
        write_file(app.path(), "packages/notes/manifest.ts", manifest);
        write_file(app.path(), "packages/notes/src/main.ts", main);
        write_file(app.path(), "packages/notes/src/lib/secret.ts", SERVER_SECRET);
        let entries = notes_starts("src/main.ts");
        assert_eq!(refused_web_build_with(app.path(), entries).await, ("app/index.tsx".to_string(), import.to_string()), "{import}");
    }
    // A file of the package that the server entry does not import is client code.
    let app = tiny_web_app("import { known } from '../packages/notes/src/client'\nexport default function Page() { return known }\n");
    write_file(app.path(), "packages/notes/manifest.ts", manifest);
    write_file(app.path(), "packages/notes/src/main.ts", main);
    write_file(app.path(), "packages/notes/src/lib/secret.ts", SERVER_SECRET);
    write_file(app.path(), "packages/notes/src/client.ts", "export const known = 1\n");
    let out = ferrobase_testlog::private_tempdir();
    let entries = notes_starts("src/main.ts");
    let watch = ferrobase_build::CompileWatch::default().with_server_entries(entries);
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, watch, ..Default::default() })
        .await
        .unwrap();
}

/// Plan wrong-side-imports, ruling 10: a type-only import of server code does not make its file server code, so a
/// route may import that file. The value import of the test above still does.
#[tokio::test]
async fn a_type_only_import_from_server_code_is_no_server_code() {
    let app = tiny_web_app("import { known } from '../packages/notes/client/p'\nexport default function Page() { return known }\n");
    write_file(app.path(), "packages/notes/server/index.ts", "import type { P } from '../client/p'\nexport const p: P | null = null\n");
    write_file(app.path(), "packages/notes/client/p.ts", "export type P = { a: number }\nexport const known = 1\n");
    let out = ferrobase_testlog::private_tempdir();
    let result =
        ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() }).await;
    assert!(result.is_ok(), "expected a build, got {:?}", result.err());
}

/// Review I1 of Task 3: the server build keeps `import { type P } from '../lib/p'` as `import '../lib/p'`, so `lib/p` runs
/// on the server and stays server code: a route that imports it is refused, with a hint. The hint names the fix of each
/// inline form that reaches the file: `import type` for `import { type P } from`, `export type` for
/// `export { type P } from` (Task 3 re-review).
#[tokio::test]
async fn an_inline_type_import_from_server_code_is_server_code() {
    let import = "import { type P } from '../lib/p'\nexport const p: P | null = null\n";
    let export = "export { type P } from '../lib/p'\n";
    // (server entry, the hint names `import type`, the hint names `export type`)
    let rows = [(import.to_string(), true, false), (export.to_string(), false, true), (format!("{import}{export}"), true, true)];
    let mut wrong = Vec::new();
    for (index, import_type, export_type) in rows {
        let app = tiny_web_app("import { known } from '../packages/notes/lib/p'\nexport default function Page() { return known }\n");
        write_file(app.path(), "packages/notes/server/index.ts", &index);
        write_file(app.path(), "packages/notes/lib/p.ts", "export type P = { a: number }\nexport const known = 1\n");
        let out = ferrobase_testlog::private_tempdir();
        let result =
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await;
        let found = match &result {
            Err(error @ ferrobase_build::BuildError::ServerCodeImported { importer, import, hint, .. }) => {
                let hint = hint.as_deref().unwrap_or_default();
                let message = error.to_string();
                Some((
                    importer.clone(),
                    import.clone(),
                    hint.contains("`import type`"),
                    hint.contains("`export type`"),
                    !hint.is_empty() && message.contains("hint:") && message.contains(hint),
                ))
            }
            _ => None,
        };
        let expected = ("app/index.tsx".to_string(), "../packages/notes/lib/p".to_string(), import_type, export_type, true);
        if found.as_ref() != Some(&expected) {
            wrong.push((index, found, result.err().map(|error| error.to_string())));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A web app that imports `react-native-safe-area-context`, with One's copy and the npm copy installed; `package` is
/// the text of its `package.json`.
fn safe_area_web_app(package: &str) -> tempfile::TempDir {
    let app =
        tiny_web_app("import { SAFE_AREA } from 'react-native-safe-area-context'\nexport default function Page() { return SAFE_AREA }\n");
    write_file(app.path(), "package.json", package);
    write_file(app.path(), "node_modules/one/dist/esm/safe-area-context/index.mjs", "export const SAFE_AREA = 'MARKER_ONE_SAFE_AREA'\n");
    write_file(
        app.path(),
        "node_modules/react-native-safe-area-context/package.json",
        "{\"name\":\"react-native-safe-area-context\",\"main\":\"index.js\"}",
    );
    write_file(app.path(), "node_modules/react-native-safe-area-context/index.js", "export const SAFE_AREA = 'MARKER_NPM_SAFE_AREA'\n");
    app
}

/// The text of every `.js` file below `out`, in the sorted order of their paths.
fn js_text(out: &Path) -> String {
    fn walk(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "js") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(out, &mut files);
    files.sort();
    files.iter().map(|file| std::fs::read_to_string(file).unwrap()).collect()
}

/// The JavaScript of the web build of the safe-area app with the `package.json` text `package`.
async fn safe_area_web_js(package: &str) -> String {
    let app = safe_area_web_app(package);
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    js_text(out.path())
}

#[tokio::test]
async fn safe_area_unlisted_is_ones_copy_on_the_web() {
    let js = safe_area_web_js("{\"name\":\"tiny\"}").await;
    assert!(js.contains("MARKER_ONE_SAFE_AREA"), "One's copy is in the bundle");
    assert!(!js.contains("MARKER_NPM_SAFE_AREA"), "the npm copy is not in the bundle");
}

#[tokio::test]
async fn safe_area_listed_keeps_its_copy_on_the_web() {
    let js = safe_area_web_js("{\"name\":\"tiny\",\"devDependencies\":{\"react-native-safe-area-context\":\"5.11.1\"}}").await;
    assert!(js.contains("MARKER_NPM_SAFE_AREA"), "the npm copy is in the bundle");
    assert!(!js.contains("MARKER_ONE_SAFE_AREA"), "One's copy is not in the bundle");
}

/// The tiny web app with the package `name` (entry `index.js` = `index`, and `t.js` = `export type T = string`), and a
/// route that imports `names` from it.
fn web_app_with_package(name: &str, index: &str, names: &str) -> tempfile::TempDir {
    let route = format!("import {{ {names} }} from '{name}'\nexport default function Page() {{ return String([{names}]) }}\n");
    let app = tiny_web_app(&route);
    write_file(app.path(), &format!("node_modules/{name}/package.json"), &format!("{{\"name\": \"{name}\", \"main\": \"index.js\"}}"));
    write_file(app.path(), &format!("node_modules/{name}/index.js"), index);
    write_file(app.path(), &format!("node_modules/{name}/t.js"), "export type T = string\n");
    app
}

/// Expo's web build runs the same Babel preset as Metro, which strips Flow types from every file of `node_modules`
/// with or without a `@flow` comment, so the web build does too (`react-native-blob-util` 0.25.1 ships Flow with no
/// comment).
#[tokio::test]
async fn a_flow_package_without_a_flow_comment_builds_on_the_web() {
    let app = web_app_with_package("typed", crate::flow_package::TYPED_INDEX, "addCode, MARKER_TYPED");
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    let js = js_text(out.path());
    assert!(js.contains("MARKER_TYPED"), "{js}");
    assert!(!js.contains("code: string"), "{js}");
}

/// Expo's web build runs Metro's Babel preset, which removes a class field with no value in every file: the web build
/// matches it for a plain script of `node_modules`, so the value that the parent sets survives. App source keeps it.
#[tokio::test]
async fn a_field_with_no_value_in_a_package_script_is_removed_on_the_web() {
    let index = "class B { constructor() { this['marker' + 'Field'] = 1 } }\nexport class A extends B { markerField; }\n";
    let app = web_app_with_package("fields", index, "A");
    write_file(app.path(), "app/local.js", "export class L { appField; }\n");
    write_file(
        app.path(),
        "app/index.tsx",
        "import { A } from 'fields'\nimport { L } from './local'\nexport default function Page() { return String([A, L]) }\n",
    );
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
    let js = js_text(out.path());
    let has_field = |name: &str| js.lines().any(|line| line.trim() == format!("{name};"));
    assert!(js.contains("this[\"markerField\"] = 1") || js.contains("this['markerField'] = 1"), "{js}");
    assert!(!has_field("markerField"), "{js}");
    assert!(has_field("appField"), "{js}");
}

/// The rules of `node_modules` scripts (the Flow parse, the class-field rule) read the path inside the app: an app in a
/// folder below one named `node_modules` keeps the standard behavior for its own source. A field with no value stays,
/// and a `.js` file with Flow types and no `@flow` comment fails with Rolldown's error.
#[tokio::test]
async fn an_app_below_a_folder_named_node_modules_keeps_the_rules_of_app_source() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("node_modules/proj");
    write_tiny_web_app(&app, "import { L } from '../lib/local'\nexport default function Page() { return String(L) }\n");
    write_file(&app, "lib/local.js", "export class L { appField; }\n");
    let out = work.path().join("out");
    let options = ferrobase_build::BuildOptions { minify: false, ..Default::default() };
    ferrobase_build::build_web(&app, &out, &options).await.unwrap();
    let js = js_text(&out);
    assert!(js.lines().any(|line| line.trim() == "appField;"), "{js}");
    write_file(&app, "lib/local.js", "export const L: number = 1\n");
    let error = ferrobase_build::build_web(&app, &work.path().join("out2"), &options).await.unwrap_err();
    assert_eq!(error.code(), "web_build_failed", "{error}");
    assert!(error.to_string().contains("lib/local.js"), "{error}");
}

/// A Flow package with no `@flow` comment and type arguments of a call fails on the web, as on native (Metro's Babel
/// reads them as comparisons or refuses the file), with the web step's error and the file's name.
#[tokio::test]
async fn a_flow_package_with_type_arguments_fails_on_the_web() {
    let index = "export const n: number = 1\nexport const m = new Map<string, number>()\n";
    let app = web_app_with_package("typed-args", index, "n, m");
    let out = ferrobase_testlog::private_tempdir();
    let error = ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap_err();
    assert_eq!(error.code(), "web_transform", "{error}");
    let ferrobase_build::BuildError::WebTransform { step, file, .. } = &error else { panic!("{error:?}") };
    assert_eq!((*step, file.as_str()), ("flow-strip", "node_modules/typed-args/index.js"), "{error}");
}
