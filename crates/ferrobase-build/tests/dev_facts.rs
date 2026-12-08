//! Facts about `rolldown_dev` that the design of web dev mode depends on
//! (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 22). An upgrade that changes one of them fails here.
//!
//! U4: the web plugin of the product runs under the dev engine of `rolldown_dev`: the virtual entry, the CSS stub
//! modules, the assets, the env report of each task, and one run with shims in which a missing export of app code is
//! still an error.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::Diagnostic;
use ferrobase_build::dev::{ChangeKind, ClientUpdate, DevOptions, DevOutput, DevWeb, FileChange, Task};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Copies `fixture` (no `node_modules`) to `to`, and links `to/node_modules` to the example app's.
fn copy_app(fixture: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(fixture).into_iter().filter_map(Result::ok) {
        let relative = entry.path().strip_prefix(fixture).unwrap();
        if relative.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    std::os::unix::fs::symlink(repo().join("example/node_modules"), to.join("node_modules")).unwrap();
}

/// A copy of `tests/fixture-routes` in a temporary directory, by its canonical path.
struct App {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl App {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes"), dir.path());
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }

    /// Writes `bytes` to the file `relative` and returns its path.
    fn write(&self, relative: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Makes `node_modules` a directory of links to each entry of the example's, and adds the package `thirdparty`, whose
    /// `index.js` imports a name that its `other.js` does not export.
    fn with_thirdparty(self) -> Self {
        let modules = self.root.join("node_modules");
        let example = std::fs::read_link(&modules).unwrap();
        std::fs::remove_file(&modules).unwrap();
        std::fs::create_dir(&modules).unwrap();
        for entry in std::fs::read_dir(&example).unwrap() {
            let entry = entry.unwrap();
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
        self.write("node_modules/thirdparty/package.json", "{\"name\": \"thirdparty\", \"main\": \"index.js\"}");
        self.write("node_modules/thirdparty/index.js", "import { notThere } from './other.js'\nexport const value = typeof notThere\n");
        self.write("node_modules/thirdparty/other.js", "export const here = 1\n");
        self
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.root.join(relative)).unwrap()
    }

    /// Every path in the copy, relative to it, sorted; the link `node_modules` is one entry.
    fn listing(&self) -> Vec<String> {
        let mut paths: Vec<String> = walkdir::WalkDir::new(&self.root)
            .into_iter()
            .map(|entry| entry.unwrap().path().strip_prefix(&self.root).unwrap().to_string_lossy().into_owned())
            .collect();
        paths.sort();
        paths
    }
}

fn update(path: PathBuf) -> FileChange {
    FileChange { path, kind: ChangeKind::Update }
}

fn create(path: PathBuf) -> FileChange {
    FileChange { path, kind: ChangeKind::Create }
}

fn output(task: &Task) -> &DevOutput {
    match &task.build {
        Ok(output) => output,
        Err(errors) => panic!("the task failed: {errors:#?}"),
    }
}

fn errors(task: &Task) -> &[Diagnostic] {
    match &task.build {
        Ok(_) => panic!("the task built; it must fail. Its warnings: {:#?}", task.warnings),
        Err(errors) => errors,
    }
}

fn text(output: &DevOutput, name: &str) -> String {
    let bytes = output.files.get(name).unwrap_or_else(|| panic!("no file {name}: {:?}", output.files.keys().collect::<Vec<_>>()));
    String::from_utf8(bytes.clone()).unwrap()
}

async fn start(app: &App) -> (DevWeb, Task) {
    DevWeb::start(&app.root, DevOptions::default()).await.unwrap()
}

/// The home page with `MARKER_HOME_PAGE` replaced by `marker`.
fn home_page(app: &App, marker: &str) -> String {
    app.read("app/index.tsx").replace("MARKER_HOME_PAGE", marker)
}

#[tokio::test]
async fn u4_the_first_build_has_the_entry_the_css_stub_and_an_asset() {
    let app = App::new();
    let before = app.listing();
    let (dev, first) = start(&app).await;
    let built = output(&first);
    assert_eq!(built.entry, "assets/entry.js");
    // Each chunk has its served map. The entry chunk holds only the virtual entry, which has no source, so Rolldown
    // gives it no map.
    assert!(built.files.contains_key("assets/chunk-app.js.map"), "{:?}", built.files.keys().collect::<Vec<_>>());
    assert!(text(built, "assets/chunk-app.js").contains("MARKER_HOME_PAGE"));
    let entry = text(built, "assets/entry.js");
    // The virtual entry: One's route table, in a dev chunk where each module registers itself.
    assert!(entry.contains("\"/app/notes/[id].tsx\""), "the entry must hold the route table");
    assert!(entry.contains("registerModule("), "the entry must be a dev chunk");
    assert!(built.css_files.is_empty(), "{:?}", built.css_files);

    let css = app.write("app/global.css", ".u4 { color: red }\n");
    let layout = app.write("app/_layout.tsx", format!("import './global.css'\n{}", app.read("app/_layout.tsx")));
    let logo = app.write("app/logo.png", [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let index =
        app.write("app/index.tsx", format!("import logo from './logo.png'\n{}export const logoUrl = logo\n", app.read("app/index.tsx")));
    let task = dev.change(&[create(css.clone()), update(layout), create(logo), update(index)]).await;
    let built = output(&task);
    assert_eq!(built.css_files, vec![css.canonicalize().unwrap()]);
    assert!(built.files.keys().any(|name| name.starts_with("assets/logo-")), "{:?}", built.files.keys().collect::<Vec<_>>());
    dev.close().await.unwrap();

    let mut expected = before;
    expected.extend(["app/global.css".to_string(), "app/logo.png".to_string()]);
    expected.sort();
    assert_eq!(app.listing(), expected, "the dev build must write no file into the app");
}

#[tokio::test]
async fn u4_r3_a_changed_file_gives_a_patch_and_the_output() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "U4_CHANGED"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    let [ClientUpdate::Patch { client, patch }] = task.updates.as_slice() else { panic!("one patch: {:#?}", task.updates) };
    assert_eq!(client, "c1");
    assert_eq!(patch.seq, 1);
    assert!(patch.code.contains("U4_CHANGED"), "{}", patch.code);
    assert!(patch.code.contains("registerFactory("), "{}", patch.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_r4_the_same_bytes_give_noop() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let changed = home_page(&app, "U4_CHANGED");
    let index = app.write("app/index.tsx", &changed);
    let task = dev.change(&[update(index.clone())]).await;
    assert!(matches!(task.updates.as_slice(), [ClientUpdate::Patch { .. }]), "{:#?}", task.updates);
    app.write("app/index.tsx", &changed);
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert_eq!(task.updates, vec![ClientUpdate::Noop { client: "c1".into() }]);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_r5_a_syntax_error_then_the_fix() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "U4_CHANGED"));
    let task = dev.change(&[update(index.clone())]).await;
    assert!(matches!(task.updates.as_slice(), [ClientUpdate::Patch { patch, .. }] if patch.seq == 1), "{:#?}", task.updates);

    let good = app.read("app/index.tsx").replace("U4_CHANGED", "U4_FIXED");
    app.write("app/index.tsx", "export default function (");
    let task = dev.change(&[update(index.clone())]).await;
    let [error] = errors(&task) else { panic!("one error: {:#?}", task.build.as_ref().err()) };
    assert_eq!((error.code.as_str(), error.file.as_deref(), error.line), ("syntax_error", Some("app/index.tsx"), Some(1)), "{error:#?}");

    app.write("app/index.tsx", &good);
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert!(
        task.updates.iter().any(|u| matches!(u, ClientUpdate::Patch { patch, .. } if patch.seq == 2 && patch.code.contains("U4_FIXED"))),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_the_env_report_is_of_each_task() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let env = app.write("lib/env.ts", "export const secret = process.env.NOT_PUBLIC\n");
    let index = app.write(
        "app/index.tsx",
        format!("import {{ secret }} from '../lib/env'\n{}export const value = secret\n", app.read("app/index.tsx")),
    );
    let task = dev.change(&[create(env), update(index)]).await;
    output(&task);
    let env_warnings: Vec<&Diagnostic> = task.warnings.iter().filter(|w| w.code == "env_not_public").collect();
    assert_eq!(env_warnings.len(), 1, "{:#?}", task.warnings);
    assert_eq!(env_warnings[0].file.as_deref(), Some("lib/env.ts"));

    let layout = app.write("app/_layout.tsx", app.read("app/_layout.tsx").replace("MARKER_ROOT_LAYOUT", "U4_LAYOUT"));
    let task = dev.change(&[update(layout)]).await;
    output(&task);
    assert!(task.warnings.iter().all(|w| w.code != "env_not_public"), "{:#?}", task.warnings);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_a_missing_export_of_a_dependency_is_shimmed_and_one_of_app_code_is_an_error() {
    let app = App::new().with_thirdparty();
    app.write("app/index.tsx", format!("import {{ value }} from 'thirdparty'\n{}export const third = value\n", app.read("app/index.tsx")));
    let (dev, first) = start(&app).await;
    output(&first);
    assert!(first.warnings.iter().any(|w| w.code == "missing_export" && w.message.contains("notThere")), "{:#?}", first.warnings);

    let y = app.write("lib/y.ts", "export const yes = 1\n");
    let x = app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n");
    let index =
        app.write("app/index.tsx", format!("import {{ x }} from '../lib/x'\n{}export const value = x\n", app.read("app/index.tsx")));
    let task = dev.change(&[create(y), create(x), update(index)]).await;
    // The error of `ferrobase build` for the same input: the importer, the place of the imported name.
    assert_eq!(
        errors(&task),
        [Diagnostic {
            code: "missing_export".into(),
            message: "\"nope\" is not exported by \"lib/y.ts\", imported by \"lib/x.ts\".".into(),
            file: Some("lib/x.ts".into()),
            line: Some(1),
            column: Some(10),
        }]
    );
    // The dependency's missing export is still a warning of the same task.
    assert!(task.warnings.iter().any(|w| w.code == "missing_export" && w.message.contains("notThere")), "{:#?}", task.warnings);
    dev.close().await.unwrap();
}

/// The diagnostics of `ferrobase build` for `app`: its errors (empty when it builds) and its warnings, each with the
/// code `missing_export` or `import_is_undefined`, sorted.
async fn production(app: &App) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    let out = tempfile::tempdir().unwrap();
    let options = ferrobase_build::BuildOptions { minify: false, ..Default::default() };
    match ferrobase_build::build_web_with_report(&app.root, &out.path().join("web"), &options).await {
        Ok(built) => (Vec::new(), of_exports(&built.warnings)),
        Err(failed) => (of_exports(&failed.error.diagnostics()), of_exports(&failed.warnings)),
    }
}

/// The diagnostics of the first task of the dev build of `app`, as `production` gives them.
async fn development(app: &App) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    let (dev, task) = start(app).await;
    dev.close().await.unwrap();
    let errors = task.build.as_ref().err().map_or_else(Vec::new, |errors| of_exports(errors));
    (errors, of_exports(&task.warnings))
}

fn of_exports(found: &[Diagnostic]) -> Vec<Diagnostic> {
    let mut found: Vec<Diagnostic> =
        found.iter().filter(|d| matches!(d.code.as_str(), "missing_export" | "import_is_undefined")).cloned().collect();
    found.sort_by(|a, b| (&a.file, a.line, a.column, &a.message).cmp(&(&b.file, b.line, b.column, &b.message)));
    found
}

/// Writes `files` and adds `import` and `export const imported = <names>` to the home page.
fn with_modules(app: &App, files: &[(&str, &str)], import: &str, names: &str) {
    for (file, text) in files {
        app.write(file, text);
    }
    app.write("app/index.tsx", format!("{import}\n{}export const imported = [{names}]\n", app.read("app/index.tsx")));
}

#[tokio::test]
async fn u4_the_missing_exports_of_app_code_are_the_errors_of_production() {
    let app = App::new();
    with_modules(
        &app,
        &[
            ("lib/y.ts", "export const yes = 1\nexport * from './z'\n"),
            ("lib/z.ts", "export const zed = 1\n"),
            // Two importers of one name, one with `as`.
            ("lib/a.ts", "import { nope } from './y'\nexport const a = nope\n"),
            ("lib/b.ts", "import { yes, nope as other } from './y'\nexport const b = [yes, other]\n"),
            // A default import.
            ("lib/c.ts", "import def from './y'\nexport const c = def\n"),
            // A re-export: an error in `d.ts`, and one in the home page, which imports the name from `d.ts`.
            ("lib/d.ts", "export { gone } from './y'\n"),
            // A name that the module re-exports with `export *` from a module that lacks it.
            ("lib/s.ts", "export * from './z'\n"),
            ("lib/u.ts", "import { starless } from './s'\nexport const u = starless\n"),
            // A type-only import: no error.
            ("lib/t.ts", "import type { T } from './y'\nimport { type U } from './y'\nexport type V = T | U\nexport const t = 1\n"),
        ],
        "import { a } from '../lib/a'\nimport { b } from '../lib/b'\nimport { c } from '../lib/c'\nimport { gone } from '../lib/d'\nimport { u } from '../lib/u'\nimport { t } from '../lib/t'",
        "a, b, c, gone, u, t",
    );
    let (production_errors, _) = production(&app).await;
    assert_eq!(production_errors.len(), 6, "{production_errors:#?}");
    let (dev_errors, _) = development(&app).await;
    assert_eq!(dev_errors, production_errors);
}

#[tokio::test]
async fn u4_a_namespace_member_that_is_not_exported_is_the_warning_of_production() {
    let app = App::new();
    with_modules(
        &app,
        &[("lib/y.ts", "export const yes = 1\n"), ("lib/e.ts", "import * as ns from './y'\nexport const e = ns.absent\n")],
        "import { e } from '../lib/e'",
        "e",
    );
    let production = production(&app).await;
    assert_eq!(production.0, Vec::new());
    assert_eq!(production.1.iter().map(|w| w.code.as_str()).collect::<Vec<_>>(), ["import_is_undefined"], "{:#?}", production.1);
    assert_eq!(development(&app).await, production);
}

#[tokio::test]
async fn u4_a_missing_export_of_a_dependency_is_the_warning_of_production() {
    let app = App::new().with_thirdparty();
    with_modules(&app, &[], "import { value } from 'thirdparty'", "value");
    let production = production(&app).await;
    assert_eq!(production.0, Vec::new());
    assert_eq!(production.1.len(), 1, "{:#?}", production.1);
    assert_eq!(production.1[0].file.as_deref(), Some("node_modules/thirdparty/index.js"));
    assert_eq!(development(&app).await, production);
}

#[tokio::test]
async fn u4_a_type_only_import_of_a_missing_name_is_no_error() {
    let app = App::new();
    with_modules(
        &app,
        &[
            ("lib/y.ts", "export const yes = 1\n"),
            ("lib/t.ts", "import type { T } from './y'\nimport { type U } from './y'\nexport type V = T | U\nexport const t = 1\n"),
        ],
        "import { t } from '../lib/t'",
        "t",
    );
    assert_eq!(production(&app).await, (Vec::new(), Vec::new()));
    assert_eq!(development(&app).await, (Vec::new(), Vec::new()));
}

#[tokio::test]
async fn u4_two_importers_of_one_missing_name_are_two_errors() {
    let app = App::new();
    with_modules(
        &app,
        &[
            ("lib/y.ts", "export const yes = 1\n"),
            ("lib/a.ts", "import { nope } from './y'\nexport const a = nope\n"),
            ("lib/b.ts", "import { nope } from './y'\nexport const b = nope\n"),
        ],
        "import { a } from '../lib/a'\nimport { b } from '../lib/b'",
        "a, b",
    );
    let (errors, _) = development(&app).await;
    let places: Vec<(Option<&str>, Option<usize>, Option<usize>)> = errors.iter().map(|e| (e.file.as_deref(), e.line, e.column)).collect();
    assert_eq!(places, [(Some("lib/a.ts"), Some(1), Some(10)), (Some("lib/b.ts"), Some(1), Some(10))], "{errors:#?}");
}

#[tokio::test]
async fn u4_a_name_missing_behind_export_star_is_an_error_at_the_importer() {
    let app = App::new();
    with_modules(
        &app,
        &[
            ("lib/z.ts", "export const zed = 1\n"),
            ("lib/s.ts", "export * from './z'\n"),
            ("lib/u.ts", "import { starless } from './s'\nexport const u = starless\n"),
        ],
        "import { u } from '../lib/u'",
        "u",
    );
    let (errors, _) = development(&app).await;
    assert_eq!(
        errors.iter().map(|e| (e.file.as_deref(), e.message.as_str())).collect::<Vec<_>>(),
        [(Some("lib/u.ts"), "\"starless\" is not exported by \"lib/s.ts\", imported by \"lib/u.ts\".")]
    );
}

/// Starts the dev build of an app whose home page uses `nope` of `lib/x.ts`, which `lib/y.ts` does not export, and
/// registers the client `c1`. The first task fails with the error in `lib/x.ts`.
async fn with_a_missing_export(app: &App) -> DevWeb {
    with_modules(
        app,
        &[("lib/y.ts", "export const yes = 1\n"), ("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n")],
        "import { x } from '../lib/x'",
        "x",
    );
    let (dev, first) = start(app).await;
    assert_eq!(errors(&first).iter().map(|e| e.file.as_deref()).collect::<Vec<_>>(), [Some("lib/x.ts")]);
    dev.register_client("c1").await;
    dev
}

#[tokio::test]
async fn u4_the_importer_fixed_gives_no_error_and_an_update() {
    let app = App::new();
    let dev = with_a_missing_export(&app).await;
    let x = app.write("lib/x.ts", "import { yes } from './y'\nexport const x = yes + 'U4_IMPORTER_FIXED'\n");
    let task = dev.change(&[update(x)]).await;
    output(&task);
    assert!(task.warnings.iter().all(|w| w.code != "missing_export"), "{:#?}", task.warnings);
    assert!(
        matches!(task.updates.as_slice(), [ClientUpdate::Patch { patch, .. }] if patch.code.contains("U4_IMPORTER_FIXED")),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_the_exporter_fixed_gives_no_error_and_an_update() {
    let app = App::new();
    let dev = with_a_missing_export(&app).await;
    let y = app.write("lib/y.ts", "export const yes = 1\nexport const nope = 'U4_EXPORTER_FIXED'\n");
    let task = dev.change(&[update(y)]).await;
    output(&task);
    assert!(task.warnings.iter().all(|w| w.code != "missing_export"), "{:#?}", task.warnings);
    assert!(
        matches!(task.updates.as_slice(), [ClientUpdate::Patch { patch, .. }] if patch.code.contains("U4_EXPORTER_FIXED")),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

/// The cost of the importer search: the parses of a task with one missing export of app code in the app of 300
/// routes, then of a second task that changes the same importer again. A count, printed, not asserted.
#[tokio::test]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u4_the_parses_of_a_missing_export_in_the_app_of_300_routes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    generate_app::generate_app(&root, &generate_app::Spec { routes: 300, seed: 1 }).unwrap();
    generate_app::link_node_modules(&root, &repo()).unwrap();
    let page = root.join("app/(g0)/section-000/page-0.tsx");
    let text = std::fs::read_to_string(&page).unwrap();
    let module = text.lines().find_map(|line| line.strip_prefix("import { m").and_then(|rest| rest.get(..2))).unwrap().to_string();
    let (dev, first) = DevWeb::start(&root, DevOptions::default()).await.unwrap();
    output(&first);
    let before = dev.importer_parses();
    std::fs::write(&page, format!("import {{ u4Missing }} from '../../../lib/m{module}'\n{text}export const u4 = u4Missing\n")).unwrap();
    let task = dev.change(&[update(page.clone())]).await;
    assert_eq!(errors(&task).len(), 1, "{:#?}", task.build.as_ref().err());
    let first_task = dev.importer_parses() - before;
    std::fs::write(&page, format!("import {{ u4Missing }} from '../../../lib/m{module}'\n{text}export const u4 = u4Missing + 1\n"))
        .unwrap();
    let task = dev.change(&[update(page)]).await;
    assert_eq!(errors(&task).len(), 1);
    let second_task = dev.importer_parses() - before - first_task;
    let importers = dev.importers_of(&root.join(format!("lib/m{module}.ts")));
    println!("u4_parses: exporter=lib/m{module}.ts importers={importers} first_task={first_task} second_task={second_task}");
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_a_removed_css_import_drops_the_stylesheet() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let css = app.write("app/global.css", ".u4 { color: red }\n");
    let original = app.read("app/_layout.tsx");
    let layout = app.write("app/_layout.tsx", format!("import './global.css'\n{original}"));
    let task = dev.change(&[create(css.clone()), update(layout.clone())]).await;
    assert_eq!(output(&task).css_files, vec![css]);
    app.write("app/_layout.tsx", &original);
    let task = dev.change(&[update(layout)]).await;
    assert_eq!(output(&task).css_files, Vec::<PathBuf>::new());
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_with_no_client_the_engine_gives_no_update() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let index = app.write("app/index.tsx", home_page(&app, "U4_CHANGED"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    // Spec 10 needs the action that a page would get; Task 12 registers an observer client for it.
    assert_eq!(task.updates, Vec::new());
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_a_full_build_in_the_same_engine_reads_a_new_route() {
    let app = App::new();
    let (dev, first) = start(&app).await;
    assert!(!text(output(&first), "assets/entry.js").contains("\"/app/extra.tsx\""));
    app.write(
        "app/extra.tsx",
        "import { Text } from 'react-native'\n\nexport default function Extra() {\n    return <Text>U4_EXTRA</Text>\n}\n",
    );
    let task = dev.full_build().await.unwrap();
    assert!(text(output(&task), "assets/entry.js").contains("\"/app/extra.tsx\""), "the full build must read the new route");
    dev.close().await.unwrap();
}
