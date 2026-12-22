//! The stored module of a data step with a `down` (plan 4c, ruling 11): the server build makes, for each such step, one
//! standalone module whose only import is `ferrobase:server/<package>`.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, ServerBundle, ServerPackageInput, build_server_bundle_with_files};
use ferrobase_js::{Bundle, RegistrationKind, RuntimeSettings, RuntimeThread};

const EXAMPLE_MODULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example/node_modules");

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// An app in a temporary directory with the files `files`, and a link to the `node_modules` of the example.
fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    std::os::unix::fs::symlink(Path::new(EXAMPLE_MODULES).canonicalize().unwrap(), dir.path().join("node_modules")).unwrap();
    for (relative, text) in files {
        write(dir.path(), relative, text);
    }
    dir
}

/// The server build of the package `demo` of `app`, with no entry file.
async fn build(app: &Path) -> Result<ServerBundle, BuildError> {
    let dir: PathBuf = app.join("packages/demo");
    let inputs = [ServerPackageInput { name: "demo", dir: &dir, entry: None, version: "1.0.0", fields_module: None, seed: None }];
    build_server_bundle_with_files(app, &inputs, "app").await.0
}

const HELPER: &str = "export const TABLE = 'MARK_HELPER_TABLE'\n";
const WITH_DOWN: &str = "import { TABLE } from '../server/helper'
export default {
    up: async ({ sql }) => { await sql`INSERT INTO demo_tags VALUES (${TABLE})` },
    down: async ({ sql }) => { await sql`DELETE FROM demo_tags` },
}
";
const UP_ONLY: &str =
    "import { TABLE } from '../server/helper'\nexport default { up: async ({ sql }) => { await sql`SELECT ${TABLE}` } }\n";

fn app_with_steps() -> tempfile::TempDir {
    app(&[
        ("packages/demo/server/helper.ts", HELPER),
        ("packages/demo/migrations/0002_tags.data.ts", WITH_DOWN),
        ("packages/demo/migrations/0003_more.data.ts", UP_ONLY),
    ])
}

/// The import specifiers of `code`: the text between the quotes of each `import … from '…'` line.
fn imports_of(code: &str) -> Vec<&str> {
    code.lines()
        .filter(|line| line.trim_start().starts_with("import ") || line.contains("import("))
        .map(|line| line.rsplit(['\'', '"']).nth(1).unwrap_or(line))
        .collect()
}

/// SM1: one module for each step with a `down`, and none for a step with an `up` only.
#[tokio::test]
async fn a_build_has_a_module_for_each_down_step() {
    let dir = app_with_steps();
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    let keys: Vec<&str> = bundle.step_modules.iter().map(|module| module.key.as_str()).collect();
    assert_eq!(keys, ["demo/0002_tags"]);
    let module = &bundle.step_modules[0];
    assert_eq!(module.package, "demo");
    assert_eq!(module.file().as_deref(), Some("server/steps/demo/0002_tags.js"));
    assert!(module.code.contains("MARK_HELPER_TABLE"), "the helper is inside the module: {}", module.code);
    assert!(!module.code.contains("0003_more"), "the module holds its own step only: {}", module.code);
    let imports = imports_of(&module.code);
    assert!(!imports.is_empty(), "the module must import the server module: {}", module.code);
    assert!(imports.iter().all(|import| *import == "ferrobase:server/demo"), "{imports:?}\n{}", module.code);
}

/// A dynamic import inside the step is inlined: the module is one module.
#[tokio::test]
async fn a_dynamic_import_of_a_step_is_inlined() {
    let lazy = "export const LAZY = 'MARK_LAZY_TABLE'\n";
    let step = "export default {
    up: async () => {},
    down: async ({ sql }) => { const { LAZY } = await import('../server/lazy'); await sql`DELETE FROM ${LAZY}` },
}
";
    let dir = app(&[("packages/demo/server/lazy.ts", lazy), ("packages/demo/migrations/0002_tags.data.ts", step)]);
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    assert_eq!(bundle.step_modules.len(), 1);
    let code = &bundle.step_modules[0].code;
    assert!(code.contains("MARK_LAZY_TABLE"), "{code}");
    assert!(imports_of(code).iter().all(|import| *import == "ferrobase:server/demo"), "{code}");
}

/// A step whose text the build cannot settle (a spread) may have a `down`, so it gets a module.
#[tokio::test]
async fn a_step_that_the_text_does_not_settle_gets_a_module() {
    let step = "const parts = { down: async () => {} }\nexport default { up: async () => {}, ...parts }\n";
    let dir = app(&[("packages/demo/migrations/0002_tags.data.ts", step)]);
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    assert_eq!(bundle.step_modules.len(), 1);
}

/// A computed key that is no literal can name `down`: the step gets a module (unknown means keep it).
#[tokio::test]
async fn a_computed_key_that_is_no_literal_gets_a_module() {
    let step = "const name = 'down'\nexport default { up: async () => {}, [name]: async () => {} }\n";
    let dir = app(&[("packages/demo/migrations/0002_tags.data.ts", step)]);
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    assert_eq!(bundle.step_modules.len(), 1);
}

/// Q2: the module of one step loads in a runtime as the entry of its package, and registers the step under its key.
#[tokio::test]
async fn one_step_builds_to_one_module() {
    let dir = app_with_steps();
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    assert_eq!(bundle.step_modules.len(), 1, "the build has the module of the step with a down");
    let module = &bundle.step_modules[0];
    let package = ferrobase_data::PackageName::parse("demo").unwrap();
    let single = Bundle::single(package, module.code.clone(), None, "stored-step");
    let (_thread, registrations) = RuntimeThread::start(&single, &RuntimeSettings::default())
        .unwrap_or_else(|error| panic!("the module does not load: {error}\n{}", module.code));
    let steps: Vec<(&str, bool)> = registrations
        .iter()
        .filter(|raw| raw.kind == RegistrationKind::MigrationStep)
        .map(|raw| (raw.job.as_deref().unwrap_or(""), raw.function))
        .collect();
    assert!(!steps.is_empty(), "the module registered no step");
    assert!(steps.iter().all(|(key, _)| *key == "demo/0002_tags"), "{steps:?}");
}
