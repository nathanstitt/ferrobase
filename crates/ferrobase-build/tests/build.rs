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
