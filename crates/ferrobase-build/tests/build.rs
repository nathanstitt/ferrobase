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
        ("id".to_string(), ferrobase_data::Scalar::Text("n1".into())),
        ("title".to_string(), ferrobase_data::Scalar::Text("  hi  ".into())),
    ]
    .into();
    use ferrobase_data::Hooks;
    assert_eq!(runtime.before_create("notes", row).unwrap()["title"], ferrobase_data::Scalar::Text("hi".into()));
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

#[tokio::test]
async fn two_packages_with_hooks_for_one_collection_fail_when_the_bundle_loads() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["alpha", "beta"] {
        std::fs::create_dir_all(dir.path().join("packages").join(name)).unwrap();
        std::fs::write(
            dir.path().join("packages").join(name).join("server.ts"),
            "import { defineHooks } from 'ferrobase:server'\nexport default defineHooks({ notes: { beforeCreate: (row) => row } })\n",
        )
        .unwrap();
    }
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    let error = match ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)) {
        Ok(_) => panic!("the bundle must not load"),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("alpha") && error.contains("beta") && error.contains("notes"), "{error}");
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
    let row: ferrobase_data::Row = [("id".to_string(), ferrobase_data::Scalar::Text("n1".into()))].into();
    assert_eq!(runtime.before_create("constructor", row).unwrap()["title"], ferrobase_data::Scalar::Text("set".into()));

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
    for source in [
        "defineHooks({ __proto__: { invoices: { beforeCreate(row) { return row } } } })",
        "defineHooks(Object.create({ invoices: {} }))",
    ] {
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
    let source = "import { defineHooks } from 'ferrobase:server'\nexport default defineHooks({ invoices: { beforeCreate: (row) => ({ ...row, hacked: String(globalThis.hacked) }) } })\n";
    let dir = app_with(&[(name, source)]);
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    let mut runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    use ferrobase_data::Hooks;
    let row: ferrobase_data::Row = [("id".to_string(), ferrobase_data::Scalar::Text("n1".into()))].into();
    assert_eq!(runtime.before_create("invoices", row).unwrap()["hacked"], ferrobase_data::Scalar::Text("undefined".into()));
}
