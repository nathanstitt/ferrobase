//! The server bundle and the web build on small apps, and the bundle loaded in the hook runtime.
use std::path::Path;

#[tokio::test]
async fn the_server_bundle_is_one_script_that_defines_the_hooks() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture");
    let bundle = ferrobase_build::build_server_bundle(&fixture).await.unwrap();
    assert!(!bundle.contains("import "), "the bundle must have no import left");
    assert!(bundle.contains("__ferrobaseHooks"));
    // The bundle must run in the hook runtime: the cross-crate check.
    let mut runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    let row: ferrobase_data::Row = [
        ("id".to_string(), ferrobase_data::Value::Text(ferrobase_data::test_id("n1"))),
        ("title".to_string(), ferrobase_data::Value::Text("  hi  ".into())),
    ]
    .into();
    use ferrobase_data::Hooks;
    assert_eq!(
        runtime.before_create(&ferrobase_data::CollectionName::parse("notes/notes").unwrap(), row).unwrap()["title"],
        ferrobase_data::Value::Text("hi".into())
    );
}

#[tokio::test]
async fn an_app_with_no_server_file_gives_an_empty_hook_table() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("packages/empty")).unwrap();
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
}

#[tokio::test]
async fn a_server_file_with_a_missing_import_fails_with_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("packages/bad")).unwrap();
    std::fs::write(dir.path().join("packages/bad/server.ts"), "import { x } from './nope'\nexport default {}\n").unwrap();
    let error = ferrobase_build::build_server_bundle(dir.path()).await.unwrap_err();
    assert!(format!("{error:#}").contains("nope"), "{error:#}");
}

#[tokio::test]
async fn a_missing_export_and_an_unresolved_package_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("packages/a")).unwrap();
    std::fs::write(dir.path().join("packages/a/dep.ts"), "export const y = 1\n").unwrap();
    std::fs::write(dir.path().join("packages/a/server.ts"), "import { wrongName } from './dep'\nexport default { wrongName }\n").unwrap();
    let error = ferrobase_build::build_server_bundle(dir.path()).await.unwrap_err();
    assert!(format!("{error:#}").contains("wrongName"), "{error:#}");

    std::fs::write(dir.path().join("packages/a/server.ts"), "import x from 'no-such-package'\nexport default { x }\n").unwrap();
    let error = ferrobase_build::build_server_bundle(dir.path()).await.unwrap_err();
    assert!(format!("{error:#}").contains("no-such-package"), "{error:#}");
}

/// A note with the test id of the name `id`.
fn note(id: &str) -> ferrobase_data::Row {
    [
        ("id".to_string(), ferrobase_data::Value::Text(ferrobase_data::test_id(id))),
        ("title".to_string(), ferrobase_data::Value::Text("x".into())),
    ]
    .into()
}

fn address(text: &str) -> ferrobase_data::CollectionName {
    ferrobase_data::CollectionName::parse(text).unwrap()
}

/// Hooks are keyed by the collection's address: the hooks of `alpha/notes` never run for `beta/notes`.
#[tokio::test]
async fn hooks_belong_to_the_collection_of_their_own_package() {
    use ferrobase_data::Hooks;
    let tagging = |tag: &str| {
        format!(
            "import {{ defineHooks }} from 'ferrobase:server'\nexport default defineHooks({{ notes: {{ beforeCreate: (row) => ({{ ...row, title: '{tag}' }}) }} }})\n"
        )
    };
    let title = |runtime: &mut ferrobase_js::HookRuntime, collection: &str| {
        runtime.before_create(&address(collection), note("n1")).unwrap()["title"].clone()
    };
    let text = |t: &str| ferrobase_data::Value::Text(t.into());

    let dir = app_with(&[("alpha", &tagging("alpha")), ("beta", "export default {}\n")]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    let mut runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    assert_eq!(title(&mut runtime, "alpha/notes"), text("alpha"));
    assert_eq!(title(&mut runtime, "beta/notes"), text("x"), "a write to beta/notes must not run alpha's hook");
    assert_eq!(runtime.hooked_collections().unwrap(), ["alpha/notes"]);

    let dir = app_with(&[("alpha", &tagging("alpha")), ("beta", &tagging("beta"))]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    let mut runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    assert_eq!(title(&mut runtime, "alpha/notes"), text("alpha"));
    assert_eq!(title(&mut runtime, "beta/notes"), text("beta"));
    assert_eq!(runtime.hooked_collections().unwrap(), ["alpha/notes", "beta/notes"]);
}

fn app_with(packages: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in packages {
        std::fs::create_dir_all(dir.path().join("packages").join(name)).unwrap();
        std::fs::write(dir.path().join("packages").join(name).join("server.ts"), source).unwrap();
    }
    dir
}

async fn load_error(source: &str) -> String {
    let dir = app_with(&[("billing", source)]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    match ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)) {
        Ok(_) => panic!("the bundle must not load: {source}"),
        Err(error) => format!("{error:#}"),
    }
}

#[tokio::test]
async fn a_default_export_that_is_not_a_plain_object_fails_with_the_package_name() {
    for source in [
        "export default undefined\n",
        "export default null\n",
        "export default 5\n",
        "export default 'text'\n",
        "export default []\n",
        "export default true\n",
        "export default () => ({})\n",
    ] {
        let error = load_error(source).await;
        assert!(error.contains("billing") && error.contains("defineHooks"), "{source}: {error}");
    }
}

#[tokio::test]
async fn bad_collection_hooks_fail_with_package_collection_and_key() {
    let hooks = "import { defineHooks } from 'ferrobase:server'\n";
    let error = load_error(&format!("{hooks}export default defineHooks({{ invoices: 5 }})\n")).await;
    assert!(error.contains("billing") && error.contains("invoices") && error.contains("got 5"), "{error}");
    let error = load_error(&format!("{hooks}export default defineHooks({{ invoices: {{ beforeCrate(row) {{ return row }} }} }})\n")).await;
    assert!(error.contains("billing") && error.contains("invoices") && error.contains("beforeCrate"), "{error}");
    let error = load_error(&format!("{hooks}export default defineHooks({{ invoices: {{ beforeCreate: 'no' }} }})\n")).await;
    assert!(error.contains("billing") && error.contains("invoices") && error.contains("beforeCreate"), "{error}");
}

#[tokio::test]
async fn an_empty_define_hooks_loads() {
    let dir = app_with(&[("notes", "import { defineHooks } from 'ferrobase:server'\nexport default defineHooks({})\n")]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
}

#[tokio::test]
async fn a_collection_named_constructor_works_and_a_bad_collection_name_fails() {
    let dir = app_with(&[(
        "notes",
        "import { defineHooks } from 'ferrobase:server'\nexport default defineHooks({ constructor: { beforeCreate: (row) => ({ ...row, title: 'set' }) } })\n",
    )]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    let mut runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    use ferrobase_data::Hooks;
    let row: ferrobase_data::Row = [("id".to_string(), ferrobase_data::Value::Text(ferrobase_data::test_id("n1")))].into();
    assert_eq!(runtime.before_create(&address("notes/constructor"), row).unwrap()["title"], ferrobase_data::Value::Text("set".into()));

    let hooks = "import { defineHooks } from 'ferrobase:server'\n";
    let error = load_error(&format!("{hooks}export default defineHooks({{ Invoices: {{ beforeCreate: (row) => row }} }})\n")).await;
    assert!(error.contains("billing") && error.contains("Invoices"), "{error}");
    let error = load_error(&format!("{hooks}export default defineHooks(JSON.parse('{{\"__proto__\": {{}}}}'))\n")).await;
    assert!(error.contains("billing") && error.contains("__proto__"), "{error}");
}

#[tokio::test]
async fn no_default_export_and_a_missing_side_effect_import_are_build_errors() {
    let dir = app_with(&[("nodefault", "export const x = 1\n")]);
    let error = ferrobase_build::build_server_bundle(dir.path()).await.unwrap_err();
    assert!(format!("{error:#}").contains("nodefault"), "{error:#}");

    let dir = app_with(&[("side", "import './nope'\nexport default {}\n")]);
    let error = ferrobase_build::build_server_bundle(dir.path()).await.unwrap_err();
    assert!(format!("{error:#}").contains("nope"), "{error:#}");
}

#[tokio::test]
async fn a_non_plain_prototype_fails_instead_of_dropping_hooks() {
    let hooks = "import { defineHooks } from 'ferrobase:server'\n";
    for source in
        ["defineHooks({ __proto__: { invoices: { beforeCreate(row) { return row } } } })", "defineHooks(Object.create({ invoices: {} }))"]
    {
        let error = load_error(&format!("{hooks}export default {source}\n")).await;
        assert!(error.contains("billing") && error.contains("defineHooks"), "{source}: {error}");
    }
    let error = load_error(&format!(
        "{hooks}export default defineHooks({{ invoices: Object.create({{ beforeCreate(row) {{ return row }} }}) }})\n"
    ))
    .await;
    assert!(error.contains("billing") && error.contains("invoices"), "{error}");
}

#[tokio::test]
async fn a_package_directory_name_is_never_run_as_code() {
    let name = "a'); globalThis.hacked = 1; ('";
    let source =
        "import { defineHooks } from 'ferrobase:server'\nexport default defineHooks({ invoices: { beforeCreate: (row) => row } })\n";
    let dir = app_with(&[(name, source)]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    let runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    assert_eq!(runtime.hooked_collections().unwrap(), [format!("{name}/invoices")]);
    let probe = format!("{bundle}\n;typeof globalThis.hacked\n");
    assert_eq!(ferrobase_js::evaluate_pure(&probe, std::time::Duration::from_secs(1)).unwrap(), r#""undefined""#);
}

/// A web app with no real dependency: a stand-in `one` package gives the two names that the entry imports.
fn tiny_web_app(index: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |relative: &str, text: &str| {
        let file = dir.path().join(relative);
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
    dir
}

#[tokio::test]
async fn a_missing_export_inside_a_dependency_is_a_warning() {
    let app = tiny_web_app("import { value } from 'thirdparty'\nexport default function Page() { return value }\n");
    let out = tempfile::tempdir().unwrap();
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
        let out = tempfile::tempdir().unwrap();
        let error = format!(
            "{:#}",
            ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
                .await
                .unwrap_err()
        );
        assert!(error.contains("index.tsx") && error.contains(needle), "{error}");
    }
}

#[tokio::test]
async fn a_type_only_import_of_the_schema_leaves_the_builder_out_of_the_server_bundle() {
    // The example's server.ts types its hooks with `import type schema from './schema'`.
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example");
    let server = std::fs::read_to_string(example.join("packages/notes/server.ts")).unwrap();
    assert!(server.contains("import type schema from './schema'"), "the example must keep its type-only import");
    let bundle = ferrobase_build::build_server_bundle(&example).await.unwrap();
    for builder_name in ["defineSchema", "madeOperands", "compileRule"] {
        assert!(!bundle.contains(builder_name), "the server bundle must not contain the builder ({builder_name})");
    }
}

// The web guard (spec 5.1): a web module must not import a file under the canonical `<app>/server/` or `ferrobase:server`.

const SERVER_SECRET: &str = "export const secret = 'MARKER_SERVER_ONLY'\n";

fn write_file(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// The web build of `app` fails with `ServerCodeImported`; gives the importer and the import, and asserts that the
/// server marker is in no output file.
async fn refused_web_build(app: &Path) -> (String, String) {
    let out = tempfile::tempdir().unwrap();
    let result = ferrobase_build::build_web(app, out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() }).await;
    let Err(error) = result else { panic!("the web build must refuse the import of server code") };
    assert_eq!(error.code(), "server_code_imported", "{error}");
    for entry in walkdir::WalkDir::new(out.path()).into_iter().map(Result::unwrap).filter(|e| e.file_type().is_file()) {
        let text = std::fs::read(entry.path()).unwrap();
        assert!(!String::from_utf8_lossy(&text).contains("MARKER_SERVER_ONLY"), "{}", entry.path().display());
    }
    match error {
        ferrobase_build::BuildError::ServerCodeImported { importer, import } => (importer, import),
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn a_web_module_that_imports_a_file_of_the_server_directory_is_refused() {
    let imports = ["../server/lib/secret", "../server/index", "ferrobase:server"];
    for import in imports {
        let app =
            tiny_web_app(&format!("import * as server from '{import}'\nexport default function Page() {{ return String(server) }}\n"));
        write_file(app.path(), "server/index.ts", "export * from './lib/secret'\n");
        write_file(app.path(), "server/lib/secret.ts", SERVER_SECRET);
        assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), import.to_string()), "{import}");
    }
    // A file of the app outside `server/` is no server code, also with `server` in its name.
    let app = tiny_web_app("import { known } from '../lib/server'\nexport default function Page() { return known }\n");
    write_file(app.path(), "lib/server.ts", "export const known = 1\n");
    write_file(app.path(), "server/lib/secret.ts", SERVER_SECRET);
    let out = tempfile::tempdir().unwrap();
    ferrobase_build::build_web(app.path(), out.path(), &ferrobase_build::BuildOptions { minify: false, ..Default::default() })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_web_module_that_imports_a_file_of_the_server_directory_through_a_symlink_is_refused() {
    // A link to a file of `server/`, and a link to the directory: the guard judges the canonical path.
    let app = tiny_web_app("import { secret } from '../lib/alias'\nexport default function Page() { return secret }\n");
    write_file(app.path(), "server/lib/secret.ts", SERVER_SECRET);
    std::os::unix::fs::symlink(app.path().join("server/lib/secret.ts"), app.path().join("lib/alias.ts")).unwrap();
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../lib/alias".to_string()));

    let app = tiny_web_app("import { secret } from '../lib/linked/lib/secret'\nexport default function Page() { return secret }\n");
    write_file(app.path(), "server/lib/secret.ts", SERVER_SECRET);
    std::os::unix::fs::symlink(app.path().join("server"), app.path().join("lib/linked")).unwrap();
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../lib/linked/lib/secret".to_string()));

    // `server/` itself a link to a directory outside the app: its real files are server code.
    let outside = tempfile::tempdir().unwrap();
    write_file(outside.path(), "lib/secret.ts", SERVER_SECRET);
    let app = tiny_web_app("import { secret } from '../server/lib/secret'\nexport default function Page() { return secret }\n");
    std::os::unix::fs::symlink(outside.path(), app.path().join("server")).unwrap();
    assert_eq!(refused_web_build(app.path()).await, ("app/index.tsx".to_string(), "../server/lib/secret".to_string()));
}
