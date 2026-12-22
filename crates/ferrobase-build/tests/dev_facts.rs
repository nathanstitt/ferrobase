//! Facts about `rolldown_dev` that the design of web dev mode depends on
//! (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 22). An upgrade that changes one of them fails here.
//!
//! U4: the web plugin of the product runs under the dev engine of `rolldown_dev`: the virtual entry, the CSS stub
//! modules, the assets, the env report of each task, and one run with shims in which a missing export of app code is
//! still an error.
//!
//! U3: `dev_mode.lazy` works with the web plugin and One's route table: the entry holds no route code, and each
//! route is a lazy compile for one client, judged by the same rules as the rest of the build.
//!
//! U2: with Fast Refresh, the refresh runtime is out of the entry: the refresh script of the dev page holds it, and the
//! page runs that script before the entry (the blocker fix of Task 30, spec 22).
//!
//! U6: a task runs the plugin's `transform` hook only for the changed module, and its React Compiler counts are of
//! that task.
//!
//! U9: the source map of a patch and of a lazy chunk gives the source line, through React Compiler and the dev footer.
use crate::generate_app;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ferrobase_build::Diagnostic;
use ferrobase_build::dev::{ChangeKind, ClientUpdate, DevOptions, DevOutput, DevWeb, FileChange, LazyChunk, LazyError, Task};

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
        let dir = ferrobase_testlog::private_tempdir();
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
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn start(app: &App) -> (DevWeb, Task) {
    DevWeb::start(&app.root, DevOptions::default()).await.unwrap()
}

/// The home page with `MARKER_HOME_PAGE` replaced by `marker`.
fn home_page(app: &App, marker: &str) -> String {
    app.read("app/index.tsx").replace("MARKER_HOME_PAGE", marker)
}

/// What a page does when it opens the route `file`: it asks for the lazy chunk and runs it. The chunk must build.
async fn visit(dev: &DevWeb, app: &App, file: &str, client: &str) -> LazyChunk {
    let lazy = chunk(dev.lazy(&id_of(app, file), client).await);
    dev.delivered(&lazy.file).await;
    lazy
}

#[tokio::test]
async fn u4_the_first_build_has_the_entry_the_css_stub_and_an_asset() {
    let app = App::new();
    let before = app.listing();
    let (dev, first) = start(&app).await;
    let built = output(&first);
    assert_eq!(built.entry, "assets/entry.js");
    let entry = text(built, "assets/entry.js");
    // The virtual entry: One's route table, in a dev chunk where each module registers itself.
    assert!(entry.contains("\"/app/notes/[id].tsx\""), "the entry must hold the route table");
    assert!(entry.contains("registerModule("), "the entry must be a dev chunk");
    assert!(built.css_files.is_empty(), "{:?}", built.css_files);
    // The routes are lazy (U3): a page asks for the two routes that it shows.
    visit(&dev, &app, "app/_layout.tsx", "c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;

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
    visit(&dev, &app, "app/index.tsx", "c1").await;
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
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let changed = home_page(&app, "U4_CHANGED");
    let index = app.write("app/index.tsx", &changed);
    let task = dev.change(&[update(index.clone())]).await;
    let [ClientUpdate::Patch { patch, .. }] = task.updates.as_slice() else { panic!("one patch: {:#?}", task.updates) };
    // The page ran the patch. (A patch that the page did not report is carried again by the next task.)
    dev.delivered(&patch.file).await;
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
    visit(&dev, &app, "app/index.tsx", "c1").await;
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
    let home = visit(&dev, &app, "app/index.tsx", "c1").await;
    assert!(home.warnings.iter().any(|w| w.code == "missing_export" && w.message.contains("notThere")), "{:#?}", home.warnings);

    let y = app.write("lib/y.ts", "export const yes = 1\n");
    let x = app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n");
    let index =
        app.write("app/index.tsx", format!("import {{ x }} from '../lib/x'\n{}export const fromX = x\n", app.read("app/index.tsx")));
    let task = dev.change(&[create(y), create(x), update(index)]).await;
    // The errors of `ferrobase build` for the same input, at the importers. Its first run (with no shims) fails, so the
    // missing export of the dependency is an error there too, and the run's warnings are not given.
    assert_eq!(
        of_exports(errors(&task)),
        [
            Diagnostic {
                code: "missing_export".into(),
                message: "\"nope\" is not exported by \"lib/y.ts\", imported by \"lib/x.ts\".".into(),
                file: Some("lib/x.ts".into()),
                line: Some(1),
                column: Some(10),
            },
            Diagnostic {
                code: "missing_export".into(),
                message: "\"notThere\" is not exported by \"node_modules/thirdparty/other.js\", imported by \"node_modules/thirdparty/index.js\"."
                    .into(),
                file: Some("node_modules/thirdparty/index.js".into()),
                line: Some(1),
                column: Some(10),
            },
        ]
    );
    assert_eq!(of_exports(&task.warnings), []);
    assert_eq!((of_exports(errors(&task)), Vec::new()), production(&app).await);
    dev.close().await.unwrap();
}

/// The diagnostics of `ferrobase build` for `app`: its errors (empty when it builds) and its warnings, each with the
/// code `missing_export` or `import_is_undefined`, sorted.
async fn production(app: &App) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    let out = ferrobase_testlog::private_tempdir();
    let options = ferrobase_build::BuildOptions { minify: false, ..Default::default() };
    match ferrobase_build::build_web_with_report(&app.root, &out.path().join("web"), &options).await {
        Ok(built) => (Vec::new(), of_exports(&built.warnings)),
        Err(failed) => (of_exports(&failed.error.diagnostics()), of_exports(&failed.warnings)),
    }
}

/// The diagnostics of the dev build of `app` when a page opens the home page (the routes are lazy, U3), as
/// `production` gives them. The first task must build: it reads no route.
async fn development(app: &App) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    let (dev, task) = start(app).await;
    output(&task);
    let lazy = dev.lazy(&id_of(app, "app/index.tsx"), "c1").await;
    dev.close().await.unwrap();
    match lazy {
        Ok(chunk) => (Vec::new(), of_exports(&chunk.warnings)),
        Err(LazyError::Failed(errors)) => (of_exports(&errors), Vec::new()),
        Err(LazyError::Unknown) => panic!("the home page is a lazy route"),
    }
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

/// The diagnostics of dev mode equal those of `ferrobase build`.
async fn assert_as_production(app: &App) {
    let production = production(app).await;
    assert_eq!(development(app).await, production, "dev mode (left) and production (right)");
}

/// The module `y.ts` of the review probes: it has `yes` and `a`, and no `nope`.
const Y: (&str, &str) = ("lib/y.ts", "export const yes = 1\nexport const a = 2\n");

#[tokio::test]
async fn u4_a_name_missing_behind_export_star_of_a_re_export_is_the_error_of_production() {
    let app = App::new();
    with_modules(
        &app,
        &[
            Y,
            ("lib/s1.ts", "export * from './d'\n"),
            ("lib/d.ts", "export { nope } from './y'\n"),
            ("lib/u.ts", "import { nope } from './s1'\nexport const u = nope\n"),
        ],
        "import { u } from '../lib/u'",
        "u",
    );
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_name_of_a_dependency_lost_behind_export_star_of_a_re_export_is_the_error_of_production() {
    let app = App::new().with_thirdparty();
    app.write("node_modules/dep3/package.json", "{\"name\":\"dep3\",\"main\":\"index.js\"}");
    app.write("node_modules/dep3/index.js", "export * from './d.js'\n");
    app.write("node_modules/dep3/d.js", "export { nope } from './inner.js'\n");
    app.write("node_modules/dep3/inner.js", "export const here = 1\n");
    with_modules(&app, &[], "import { nope } from 'dep3'", "nope");
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_computed_namespace_member_is_the_warning_of_production() {
    let app = App::new();
    with_modules(&app, &[Y, ("lib/e.ts", "import * as ns from './y'\nexport const e = ns['nope']\n")], "import { e } from '../lib/e'", "e");
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_member_of_a_re_exported_namespace_is_the_warning_of_production() {
    let app = App::new();
    with_modules(
        &app,
        &[Y, ("lib/s.ts", "export * as ns from './y'\n"), ("lib/e.ts", "import { ns } from './s'\nexport const e = ns.nope\n")],
        "import { e } from '../lib/e'",
        "e",
    );
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_parameter_that_shadows_a_namespace_is_no_warning() {
    let app = App::new();
    with_modules(
        &app,
        &[Y, ("lib/e.ts", "import * as ns from './y'\nexport const e = ns.nope\nexport function f(ns: any) { return ns.nope }\n")],
        "import { e, f } from '../lib/e'",
        "e, f",
    );
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_namespace_member_beside_a_missing_export_of_app_code_is_as_production() {
    // A failed lazy compile gives no warnings, so the change comes as a task, which gives both lists.
    let app = App::new();
    let (dev, _) = start(&app).await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    with_modules(
        &app,
        &[
            Y,
            ("lib/e.ts", "import * as ns from './y'\nexport const e = ns.nope\n"),
            ("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n"),
        ],
        "import { e } from '../lib/e'\nimport { x } from '../lib/x'",
        "e, x",
    );
    let changes = ["lib/y.ts", "lib/e.ts", "lib/x.ts"].map(|file| create(app.root.join(file)));
    let task = dev.change(&[changes.as_slice(), &[update(app.root.join("app/index.tsx"))]].concat()).await;
    dev.close().await.unwrap();
    let development = (of_exports(errors(&task)), of_exports(&task.warnings));
    assert_eq!(development, production(&app).await, "dev mode (left) and production (right)");
}

#[tokio::test]
async fn u4_a_namespace_member_beside_a_missing_export_of_a_dependency_is_as_production() {
    let app = App::new().with_thirdparty();
    with_modules(
        &app,
        &[Y, ("lib/e.ts", "import * as ns from './y'\nexport const e = ns.nope\n")],
        "import { e } from '../lib/e'\nimport { value } from 'thirdparty'",
        "e, value",
    );
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_re_export_chain_of_a_dependency_is_as_production() {
    let app = App::new().with_thirdparty();
    app.write("node_modules/dep2/package.json", "{\"name\":\"dep2\",\"main\":\"index.js\"}");
    app.write("node_modules/dep2/index.js", "export { nope } from './inner.js'\n");
    app.write("node_modules/dep2/inner.js", "export const here = 1\n");
    with_modules(&app, &[], "import { nope } from 'dep2'", "nope");
    assert_as_production(&app).await;
}

#[tokio::test]
async fn u4_a_missing_export_of_app_code_beside_one_of_a_dependency_is_as_production() {
    let app = App::new().with_thirdparty();
    with_modules(
        &app,
        &[Y, ("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n")],
        "import { x } from '../lib/x'\nimport { value } from 'thirdparty'",
        "x, value",
    );
    assert_as_production(&app).await;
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
/// registers the client `c1`, which opens the home page. The lazy compile fails with the error in `lib/x.ts`. The route
/// then leaves the build (fix round 3, item 2): the next task builds.
async fn with_a_missing_export(app: &App) -> DevWeb {
    with_modules(
        app,
        &[("lib/y.ts", "export const yes = 1\n"), ("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n")],
        "import { x } from '../lib/x'",
        "x",
    );
    let (dev, first) = start(app).await;
    output(&first);
    dev.register_client("c1").await;
    let errors = failed(dev.lazy(&id_of(app, "app/index.tsx"), "c1").await);
    assert_eq!(errors.iter().map(|e| e.file.as_deref()).collect::<Vec<_>>(), [Some("lib/x.ts")]);
    let task = dev.change(&[update(app.root.join("app/_layout.tsx"))]).await;
    assert!(task.transformed.iter().all(|m| !m.contains("lib/x.ts")), "{:#?}", task.transformed);
    output(&task);
    dev
}

/// After a fix, the task builds with no missing export, and the page that got the error asks for the route again
/// and gets the fixed code.
#[tokio::test]
async fn u4_the_importer_fixed_gives_no_error_and_the_fixed_route() {
    let app = App::new();
    let dev = with_a_missing_export(&app).await;
    let x = app.write("lib/x.ts", "import { yes } from './y'\nexport const x = yes + 'U4_IMPORTER_FIXED'\n");
    let task = dev.change(&[update(x)]).await;
    output(&task);
    assert!(task.warnings.iter().all(|w| w.code != "missing_export"), "{:#?}", task.warnings);
    let home = visit(&dev, &app, "app/index.tsx", "c1").await;
    assert!(home.code.contains("U4_IMPORTER_FIXED"), "{}", home.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u4_the_exporter_fixed_gives_no_error_and_the_fixed_route() {
    let app = App::new();
    let dev = with_a_missing_export(&app).await;
    let y = app.write("lib/y.ts", "export const yes = 1\nexport const nope = 'U4_EXPORTER_FIXED'\n");
    let task = dev.change(&[update(y)]).await;
    output(&task);
    assert!(task.warnings.iter().all(|w| w.code != "missing_export"), "{:#?}", task.warnings);
    let home = visit(&dev, &app, "app/index.tsx", "c1").await;
    assert!(home.code.contains("U4_EXPORTER_FIXED"), "{}", home.code);
    dev.close().await.unwrap();
}

/// The cost of the importer search: the parses of a task with one missing export of app code in the app of 300
/// routes, then of a second task that changes the same importer again. A count, printed, not asserted.
#[tokio::test]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u4_the_parses_of_a_missing_export_in_the_app_of_300_routes() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    generate_app::generate_app(&root, &generate_app::Spec { routes: 300, seed: 1 }).unwrap();
    generate_app::link_node_modules(&root, &repo()).unwrap();
    let page = root.join("app/(g0)/section-000/page-0.tsx");
    let text = std::fs::read_to_string(&page).unwrap();
    let module = text.lines().find_map(|line| line.strip_prefix("import { m").and_then(|rest| rest.get(..2))).unwrap().to_string();
    let (dev, first) = DevWeb::start(&root, DevOptions::default()).await.unwrap();
    output(&first);
    // The routes are lazy (U3): a page that opened each route gives the graph of the whole app, the case of most cost.
    for id in dev.lazy_ids() {
        chunk(dev.lazy(&id, "c1").await);
    }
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

/// The marker text of each route file of `tests/fixture-routes` (a copy of the constant of `tests/facts.rs`).
const ROUTE_MARKERS: [&str; 5] =
    ["MARKER_ROOT_LAYOUT", "MARKER_HOME_PAGE", "MARKER_NOTES_LAYOUT", "MARKER_NOTES_INDEX", "MARKER_NOTE_PAGE"];

/// The proxy id of the lazy route `file` (relative to the app).
fn id_of(_app: &App, file: &str) -> String {
    format!("{file}?rolldown-lazy=1")
}

fn chunk(result: Result<LazyChunk, LazyError>) -> LazyChunk {
    match result {
        Ok(chunk) => chunk,
        Err(error) => panic!("the lazy compile failed: {error:#?}"),
    }
}

fn failed(result: Result<LazyChunk, LazyError>) -> Vec<Diagnostic> {
    match result {
        Ok(chunk) => panic!("the lazy compile built; it must fail. Its warnings: {:#?}", chunk.warnings),
        Err(LazyError::Failed(errors)) => errors,
        Err(LazyError::Unknown) => panic!("the id is unknown; the compile must fail"),
    }
}

#[tokio::test]
async fn u3_the_entry_has_no_route_code_and_asks_for_it() {
    let app = App::new();
    let (dev, first) = start(&app).await;
    let built = output(&first);
    for (name, bytes) in &built.files {
        let code = String::from_utf8_lossy(bytes);
        for marker in ROUTE_MARKERS {
            assert!(!code.contains(marker), "{name} has the code of {marker}: the routes must be lazy");
        }
    }
    assert!(text(built, "assets/entry.js").contains("requestLazy("), "the entry must ask for each route");
    // A proxy module is Rolldown's own template, not a module of the app, and Rolldown gives it to no plugin's
    // `transform` hook (a fact: the plugin has no case for it, so a proxy would be in `transformed` if it did).
    assert!(first.transformed.iter().all(|m| !m.contains("rolldown-lazy")), "{:#?}", first.transformed);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_lazy_route_is_factories_for_one_client() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let lazy = chunk(dev.lazy(&id_of(&app, "app/notes/[id].tsx"), "c1").await);
    assert!(lazy.code.contains("MARKER_NOTE_PAGE"), "{}", lazy.code);
    assert!(lazy.code.contains("registerFactory("), "{}", lazy.code);
    assert!(lazy.file.starts_with("lazy_compile_"), "{}", lazy.file);
    assert!(lazy.map.as_deref().is_some_and(|map| map.contains("app/notes/[id].tsx")), "{:?}", lazy.map);
    let ids = dev.lazy_ids();
    let scan = ferrobase_build::scan_routes(&app.root).unwrap();
    let mut files: Vec<String> =
        scan.routes.iter().flat_map(|r| std::iter::once(&r.file).chain(&r.fallback)).map(|f| id_of(&app, &f.to_string_lossy())).collect();
    files.sort();
    files.dedup();
    assert_eq!(ids, files);
    assert!(ids.iter().all(|id| id.ends_with("?rolldown-lazy=1")));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_an_unknown_id_is_refused_and_no_file_is_read() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    assert!(matches!(dev.lazy("/etc/passwd?rolldown-lazy=1", "c1").await, Err(LazyError::Unknown)));
    assert!(matches!(dev.lazy(&id_of(&app, "package.json"), "c1").await, Err(LazyError::Unknown)));
    // A module of the app that is no route, and a route with no query, are no lazy routes either.
    assert!(matches!(dev.lazy(&id_of(&app, "lib/shared.tsx"), "c1").await, Err(LazyError::Unknown)));
    assert!(matches!(dev.lazy(&format!("{}/app/index.tsx", app.root.display()), "c1").await, Err(LazyError::Unknown)));
    let index = app.write("app/index.tsx", home_page(&app, "U3_CHANGED"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert!(task.transformed.iter().all(|m| m != "package.json" && m != "lib/shared.tsx"), "{:#?}", task.transformed);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_json_and_a_text_import_work_in_a_lazy_chunk() {
    let app = App::new();
    app.write("lib/data.json", "{\"u3\":\"U3_JSON\",\"not-a-name\":2}\n");
    app.write("lib/note.txt", "U3_TEXT\n");
    app.write(
        "app/data.tsx",
        "import data, { u3 } from '../lib/data.json'\nimport note from '../lib/note.txt'\n\nexport default function Data() {\n    return [data, u3, note]\n}\n",
    );
    let (dev, first) = start(&app).await;
    output(&first);
    let lazy = chunk(dev.lazy(&id_of(&app, "app/data.tsx"), "c1").await);
    assert!(lazy.code.contains("U3_JSON"), "{}", lazy.code);
    assert!(lazy.code.contains("U3_TEXT"), "{}", lazy.code);
    // A named import of a key is no missing export, as in the production build.
    assert!(lazy.warnings.iter().all(|w| w.code != "missing_export"), "{:#?}", lazy.warnings);
    dev.close().await.unwrap();
}

/// The CSS of a route is read when a page asks for the route: the first build has no stylesheet, the output of the
/// lazy compile has it.
#[tokio::test]
async fn u3_the_css_of_a_lazy_route_is_in_the_output_of_its_compile() {
    let app = App::new();
    let css = app.write("app/global.css", ".u3 { color: red }\n");
    app.write("app/_layout.tsx", format!("import './global.css'\n{}", app.read("app/_layout.tsx")));
    let (dev, first) = start(&app).await;
    assert_eq!(output(&first).css_files, Vec::<PathBuf>::new());
    let layout = chunk(dev.lazy(&id_of(&app, "app/_layout.tsx"), "c1").await);
    assert_eq!(layout.output.css_files, vec![css]);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_changed_route_file_that_no_client_ran_is_in_the_next_lazy_chunk() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let notes = app.write("app/notes/index.tsx", app.read("app/notes/index.tsx").replace("MARKER_NOTES_INDEX", "U3_CHANGED"));
    let task = dev.change(&[update(notes)]).await;
    output(&task);
    let lazy = chunk(dev.lazy(&id_of(&app, "app/notes/index.tsx"), "c1").await);
    assert!(lazy.code.contains("U3_CHANGED"), "{}", lazy.code);
    assert!(!lazy.code.contains("MARKER_NOTES_INDEX"), "{}", lazy.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_the_read_rule_judges_a_lazy_compile() {
    let app = App::new();
    app.write(".env", "U3_SECRET=1\n");
    app.write("app/secret.tsx", "import secret from '../.env'\n\nexport default function Secret() {\n    return secret\n}\n");
    let (dev, first) = start(&app).await;
    output(&first);
    let errors = failed(dev.lazy(&id_of(&app, "app/secret.tsx"), "c1").await);
    assert!(errors.iter().any(|e| e.code == "file_refused"), "{errors:#?}");
    assert!(errors.iter().all(|e| !e.message.contains(&app.root.display().to_string())), "no absolute path: {errors:#?}");
    dev.close().await.unwrap();
}

/// Rule D35 for a lazy compile: the compile itself links nothing, so the missing export is found in the rebuild that
/// follows it, and `lazy` gives the error of `ferrobase build` at the importer.
#[tokio::test]
async fn u3_a_missing_export_in_a_lazy_route_is_the_error_of_production() {
    let app = App::new();
    app.write("lib/y.ts", "export const yes = 1\n");
    app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n");
    app.write(
        "app/notes/index.tsx",
        format!("import {{ x }} from '../../lib/x'\n{}export const value = x\n", app.read("app/notes/index.tsx")),
    );
    let (production_errors, _) = production(&app).await;
    assert_eq!(production_errors.len(), 1, "{production_errors:#?}");
    let (dev, first) = start(&app).await;
    // No page asked for the route: the first build does not read it.
    output(&first);
    let errors = failed(dev.lazy(&id_of(&app, "app/notes/index.tsx"), "c1").await);
    assert_eq!(of_exports(&errors), production_errors);
    dev.close().await.unwrap();
}

/// The time of `lazy` in the app of 300 routes: the compile, and the rebuild that it waits for (rule D35). The first
/// route, then the 300th after the other 299. Printed, not asserted.
#[tokio::test]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u3_the_time_of_a_lazy_route_in_the_app_of_300_routes() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    generate_app::generate_app(&root, &generate_app::Spec { routes: 300, seed: 1 }).unwrap();
    generate_app::link_node_modules(&root, &repo()).unwrap();
    let started = std::time::Instant::now();
    let (dev, first) = DevWeb::start(&root, DevOptions::default()).await.unwrap();
    output(&first);
    let start_ms = started.elapsed().as_millis();
    let ids = dev.lazy_ids();
    let mut times = Vec::new();
    for id in &ids {
        let started = std::time::Instant::now();
        chunk(dev.lazy(id, "c1").await);
        times.push(started.elapsed().as_millis());
    }
    let total: u128 = times.iter().sum();
    println!(
        "u3_lazy: routes={} start_ms={start_ms} first_ms={} last_ms={} total_ms={total}",
        ids.len(),
        times.first().copied().unwrap_or_default(),
        times.last().copied().unwrap_or_default()
    );
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_missing_export_of_a_dependency_in_a_lazy_route_is_the_warning_of_production() {
    let app = App::new().with_thirdparty();
    app.write(
        "app/notes/index.tsx",
        format!("import {{ value }} from 'thirdparty'\n{}export const third = value\n", app.read("app/notes/index.tsx")),
    );
    let (_, production_warnings) = production(&app).await;
    assert_eq!(production_warnings.len(), 1, "{production_warnings:#?}");
    let (dev, _) = start(&app).await;
    let lazy = chunk(dev.lazy(&id_of(&app, "app/notes/index.tsx"), "c1").await);
    assert_eq!(of_exports(&lazy.warnings), production_warnings);
    dev.close().await.unwrap();
}

// Task 2, fix round 1. These tests run in the debug profile too, where Rolldown checks with `debug_assert!` that no
// module completes its load two times.

/// The text of `file` in a fresh copy of the fixture.
fn original(file: &str) -> String {
    App::new().read(file)
}

#[tokio::test]
async fn u3_a_syntax_error_in_a_lazy_route_then_its_fix_builds() {
    let app = App::new();
    let notes = app.write("app/notes/index.tsx", "export default function (");
    let (dev, first) = start(&app).await;
    output(&first);
    let errors = failed(dev.lazy(&id_of(&app, "app/notes/index.tsx"), "c1").await);
    assert!(errors.iter().any(|e| e.code == "syntax_error"), "{errors:#?}");
    app.write("app/notes/index.tsx", original("app/notes/index.tsx"));
    output(&dev.change(&[update(notes)]).await);
    let fixed = chunk(dev.lazy(&id_of(&app, "app/notes/index.tsx"), "c1").await);
    assert!(fixed.code.contains("MARKER_NOTES_INDEX"), "{}", fixed.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_refused_file_behind_a_lib_module_then_its_fix_builds() {
    let app = App::new();
    app.write(".env", "U3_SECRET=1\n");
    let sec = app.write("lib/sec.ts", "import secret from '../.env'\nexport const s = secret\n");
    app.write("app/secret.tsx", "import { s } from '../lib/sec'\nexport default function Secret() { return 'U3_SECRET_PAGE' + s }\n");
    let (dev, first) = start(&app).await;
    output(&first);
    let errors = failed(dev.lazy(&id_of(&app, "app/secret.tsx"), "c1").await);
    assert!(errors.iter().any(|e| e.code == "file_refused"), "{errors:#?}");
    app.write("lib/sec.ts", "export const s = 'public'\n");
    output(&dev.change(&[update(sec)]).await);
    let fixed = chunk(dev.lazy(&id_of(&app, "app/secret.tsx"), "c1").await);
    assert!(fixed.code.contains("U3_SECRET_PAGE"), "{}", fixed.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_failed_route_blocks_no_other_route_and_opens_after_its_fix() {
    let app = App::new();
    // The server code of part 3a: the web guard refuses an import of a file under `packages/<name>/server/`.
    app.write("packages/notes/server/index.ts", "export const hooks = {}\n");
    let route = app.write(
        "app/srv.tsx",
        "import { hooks } from '../packages/notes/server/index'\nexport default function Page() { return String(hooks) }\n",
    );
    let (dev, first) = start(&app).await;
    output(&first);
    // Route A fails.
    let errors = failed(dev.lazy(&id_of(&app, "app/srv.tsx"), "c1").await);
    assert!(errors.iter().any(|e| e.code == "server_code_imported"), "{errors:#?}");
    // Route B opens and works.
    let other = chunk(dev.lazy(&id_of(&app, "app/notes/[id].tsx"), "c1").await);
    assert!(other.code.contains("MARKER_NOTE_PAGE"), "{}", other.code);
    dev.delivered(&other.file).await;
    // A task of a change of B builds too.
    let note = app.write("app/notes/[id].tsx", app.read("app/notes/[id].tsx").replace("MARKER_NOTE_PAGE", "U3_NOTE_CHANGED"));
    output(&dev.change(&[update(note)]).await);
    // Route A, fixed, opens.
    app.write("app/srv.tsx", "export default function Page() { return 'U3_SRV_FIXED' }\n");
    output(&dev.change(&[update(route)]).await);
    let fixed = chunk(dev.lazy(&id_of(&app, "app/srv.tsx"), "c1").await);
    assert!(fixed.code.contains("U3_SRV_FIXED"), "{}", fixed.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_route_after_a_syntax_error_in_a_held_route_fails_with_it_and_opens_after_the_fix() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let index = app.root.join("app/index.tsx");
    let good = app.read("app/index.tsx");
    app.write("app/index.tsx", "export default function (");
    errors(&dev.change(&[update(index.clone())]).await);
    // The home page is held by a page, so each build retries it until its fix (Rolldown's rule for a broken file
    // that the graph needs): a compile of another route fails with its error, and not with a broken engine.
    let errors = failed(dev.lazy(&id_of(&app, "app/notes/[id].tsx"), "c1").await);
    assert_eq!(errors.iter().map(|e| (e.code.as_str(), e.file.as_deref())).collect::<Vec<_>>(), [("syntax_error", Some("app/index.tsx"))]);
    app.write("app/index.tsx", &good);
    output(&dev.change(&[update(index)]).await);
    let note = chunk(dev.lazy(&id_of(&app, "app/notes/[id].tsx"), "c1").await);
    assert!(note.code.contains("MARKER_NOTE_PAGE"), "{}", note.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_two_lazy_compiles_and_a_change_at_the_same_time_each_get_their_own_result() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c3").await;
    visit(&dev, &app, "app/index.tsx", "c3").await;
    let changes = [update(app.write("app/index.tsx", home_page(&app, "U3_JOINED")))];
    let (note, notes) = (id_of(&app, "app/notes/[id].tsx"), id_of(&app, "app/notes/index.tsx"));
    let (a, b, task) = tokio::join!(dev.lazy(&note, "c1"), dev.lazy(&notes, "c2"), dev.change(&changes));
    assert!(chunk(a).code.contains("MARKER_NOTE_PAGE"));
    assert!(chunk(b).code.contains("MARKER_NOTES_INDEX"));
    output(&task);
    // The change's update is the change's: the page that holds the home page gets its patch.
    assert!(
        task.updates
            .iter()
            .any(|u| matches!(u, ClientUpdate::Patch { client, patch } if client == "c3" && patch.code.contains("U3_JOINED"))),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_dropped_lazy_compile_leaves_nothing_for_the_next_call() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    {
        // The page goes away after its compile ended, while the call waits for the build that follows the compile: the
        // future runs until the event "a compile ended", and then it is dropped.
        let note = id_of(&app, "app/notes/[id].tsx");
        let lazy = dev.lazy(&note, "c1");
        tokio::pin!(lazy);
        tokio::select! {
            biased;
            () = dev.lazy_compile_ended() => {}
            _ = &mut lazy => panic!("the call ended before it was dropped"),
        }
    }
    let index = app.write("app/index.tsx", home_page(&app, "U3_AFTER_DROP"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    // The task is the change's alone: no module of the dropped compile was transformed in it.
    assert!(task.transformed.iter().all(|m| !m.starts_with("app/notes/")), "{:#?}", task.transformed);
    let note = chunk(dev.lazy(&id_of(&app, "app/notes/[id].tsx"), "c1").await);
    assert!(note.code.contains("MARKER_NOTE_PAGE"), "{}", note.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_held_route_with_an_error_then_its_fix_gives_a_patch() {
    let app = App::new();
    app.write("lib/y.ts", "export const yes = 1\n");
    app.write("lib/x.ts", "import { yes } from './y'\nexport const x = yes\n");
    app.write("app/index.tsx", format!("import {{ x }} from '../lib/x'\n{}export const imported = [x]\n", app.read("app/index.tsx")));
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let x = app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n");
    let task = dev.change(&[update(x.clone())]).await;
    assert_eq!(errors(&task).iter().map(|e| e.file.as_deref()).collect::<Vec<_>>(), [Some("lib/x.ts")]);
    app.write("lib/x.ts", "import { yes } from './y'\nexport const x = yes + 'U3_FIXED'\n");
    let task = dev.change(&[update(x)]).await;
    output(&task);
    assert!(
        task.updates
            .iter()
            .any(|u| matches!(u, ClientUpdate::Patch { client, patch } if client == "c1" && patch.code.contains("U3_FIXED"))),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

/// Fix round 4, item 1: the page `c1` holds the note page; a change breaks `lib/z.ts`, which the note page imports;
/// then the page `asker` asks for the note page and gets the error. The route stays in the build, because a page holds
/// it: the fix reaches `c1` as a patch.
async fn a_held_route_that_fails_for_a_page_stays(asker: &str) {
    let app = App::new();
    app.write("lib/z.ts", "export const yes = 1\n");
    let note = "app/notes/[id].tsx";
    app.write(note, format!("import {{ yes }} from '../../lib/z'\nexport const zz = yes\n{}", app.read(note)));
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, note, "c1").await;
    let z = app.write("lib/z.ts", "export const no = 1\n");
    errors(&dev.change(&[update(z.clone())]).await);
    dev.register_client(asker).await;
    let failed = failed(dev.lazy(&id_of(&app, note), asker).await);
    assert!(failed.iter().any(|e| e.code == "missing_export"), "{failed:#?}");
    app.write("lib/z.ts", "export const yes = 'U3_HELD_FIXED'\n");
    let task = dev.change(&[update(z)]).await;
    output(&task);
    assert!(
        task.updates
            .iter()
            .any(|u| matches!(u, ClientUpdate::Patch { client, patch } if client == "c1" && patch.code.contains("U3_HELD_FIXED"))),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

/// The guard of the web dev build follows the `server` of the compiled manifest that the options carry in the watch.
#[tokio::test]
async fn u3_a_file_of_the_manifest_server_graph_is_refused() {
    let app = App::new();
    app.write("packages/notes/src/main.ts", "import './lib/secret'\n");
    app.write("packages/notes/src/lib/secret.ts", "export const secret = 'MARKER_SERVER_ONLY'\n");
    app.write(
        "app/srv.tsx",
        "import { secret } from '../packages/notes/src/lib/secret'\nexport default function Page() { return secret }\n",
    );
    let entries =
        ferrobase_build::ServerEntries::from([("notes".to_string(), ferrobase_build::ServerStart::of(Some("src/main.ts"), None))]);
    let options = DevOptions { watch: ferrobase_build::CompileWatch::default().with_server_entries(entries), ..DevOptions::default() };
    let (dev, first) = DevWeb::start(&app.root, options).await.unwrap();
    output(&first);
    let errors = failed(dev.lazy(&id_of(&app, "app/srv.tsx"), "c1").await);
    assert!(errors.iter().any(|e| e.code == "server_code_imported"), "{errors:#?}");
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_route_that_a_page_holds_stays_when_another_page_fails_on_it() {
    a_held_route_that_fails_for_a_page_stays("c2").await;
}

#[tokio::test]
async fn u3_a_route_that_a_page_holds_stays_when_the_same_page_asks_again() {
    a_held_route_that_fails_for_a_page_stays("c1").await;
}

/// Fix round 4, item 1, when the compile itself fails: a syntax error in the note page, which `c1` holds; `c2` asks
/// for it and gets the error; the fix reaches `c1` as a patch. (This path marks the proxy as not asked for, which
/// takes no route out of the graph, so it passed before the fix too: it guards the rule on this path.)
#[tokio::test]
async fn u3_a_route_that_a_page_holds_stays_when_its_compile_fails_for_another_page() {
    let app = App::new();
    let note = "app/notes/[id].tsx";
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, note, "c1").await;
    let file = app.write(note, format!("{}\nexport const broken = (\n", original(note)));
    errors(&dev.change(&[update(file.clone())]).await);
    dev.register_client("c2").await;
    failed(dev.lazy(&id_of(&app, note), "c2").await);
    app.write(note, original(note).replace("MARKER_NOTE_PAGE", "U3_HELD_SYNTAX_FIXED"));
    let task = dev.change(&[update(file)]).await;
    output(&task);
    assert!(
        task.updates
            .iter()
            .any(|u| matches!(u, ClientUpdate::Patch { client, patch } if client == "c1" && patch.code.contains("U3_HELD_SYNTAX_FIXED"))),
        "{:#?}",
        task.updates
    );
    dev.close().await.unwrap();
}

/// Group 3 fixes, item 2: a page that closes holds no route any more. Each page load is a new client, so a reload is
/// this case too. The page `c1` holds the note page and closes; a change breaks `lib/z.ts`, which the note page
/// imports; a new page `c2` asks for the note page and gets the error. No page holds the route, so it leaves the build,
/// and the other routes open for `c2`.
#[tokio::test]
async fn u3_a_route_that_only_a_removed_page_held_leaves_the_build_when_it_fails() {
    let app = App::new();
    app.write("lib/z.ts", "export const yes = 1\n");
    let note = "app/notes/[id].tsx";
    app.write(note, format!("import {{ yes }} from '../../lib/z'\nexport const zz = yes\n{}", app.read(note)));
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/_layout.tsx", "c1").await;
    visit(&dev, &app, note, "c1").await;
    assert_eq!(dev.kept().held_routes, 2);
    dev.remove_client("c1").await;
    assert_eq!(dev.kept().held_routes, 0, "a route that only a removed page held is held no more");
    let z = app.write("lib/z.ts", "export const no = 1\n");
    errors(&dev.change(&[update(z)]).await);
    dev.register_client("c2").await;
    let failed = failed(dev.lazy(&id_of(&app, note), "c2").await);
    assert!(failed.iter().any(|e| e.code == "missing_export"), "{failed:#?}");
    for other in ["app/index.tsx", "app/notes/index.tsx"] {
        visit(&dev, &app, other, "c2").await;
    }
    dev.close().await.unwrap();
}

/// Group 3 fixes, item 2: a reload is a new client, and the old one is removed. The new page holds the route; the old
/// page gets no update.
#[tokio::test]
async fn u3_a_reload_is_a_new_page_and_the_old_one_removed() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    dev.register_client("c2").await;
    dev.remove_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c2").await;
    assert_eq!(dev.kept().held_routes, 1);
    let index = app.write("app/index.tsx", home_page(&app, "U3_RELOADED"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    let [ClientUpdate::Patch { client, patch }] = task.updates.as_slice() else { panic!("one patch, for c2 only: {:#?}", task.updates) };
    assert_eq!(client, "c2");
    assert!(patch.code.contains("U3_RELOADED"), "{}", patch.code);
    dev.close().await.unwrap();
}

/// Group 4 fixes, item 3: a page that is not registered holds no route, so a lazy compile for it adds no hold that
/// nothing would remove.
#[tokio::test]
async fn u3_a_lazy_compile_for_a_client_that_is_not_registered_holds_nothing() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    visit(&dev, &app, "app/index.tsx", "never-registered").await;
    assert_eq!(dev.kept().held_routes, 0);
    dev.register_client("c1").await;
    dev.remove_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    assert_eq!(dev.kept().held_routes, 0, "a removed client holds nothing");
    dev.close().await.unwrap();
}

/// Group 4 fixes, item 3, the other order: the page goes while its lazy compile runs. The test holds the call before
/// it records the route, removes the client, and then lets the call end: the route is not held.
#[tokio::test]
async fn u3_a_client_removed_while_its_lazy_compile_runs_holds_nothing() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let dev = std::sync::Arc::new(dev);
    dev.register_client("c1").await;
    let gate = dev.hold_lazy_ends().await;
    let id = id_of(&app, "app/index.tsx");
    let call = ferrobase_spawn::spawn({
        let dev = dev.clone();
        async move { dev.lazy(&id, "c1").await }
    });
    // An event: the compile ended; the call goes on, and waits at the gate before it records the route.
    dev.lazy_compile_ended().await;
    dev.remove_client("c1").await;
    drop(gate);
    chunk(call.await.unwrap());
    assert_eq!(dev.kept().held_routes, 0);
    let Ok(dev) = std::sync::Arc::try_unwrap(dev) else { panic!("the call ended, so it holds no clone") };
    dev.close().await.unwrap();
}

/// The module ids of the factories of a patch, sorted: the first argument of each `registerFactory(`.
fn factory_ids(code: &str) -> Vec<String> {
    let mut ids: Vec<String> = code
        .split("registerFactory(")
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start();
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let rest = &rest[1..];
            rest.find(quote).map(|end| rest[..end].to_string())
        })
        .collect();
    ids.sort();
    ids
}

/// Fact U5, pinned (group 3 fixes, item 1): a page holds two routes that import one shared component. The first patch
/// of the component carries the changed module and the virtual entry (the engine has no record that the page holds the
/// modules of the first build), and the next patch only the changed module. No importer is carried, because the page
/// reported each chunk and patch as run (`DevWeb::delivered`).
#[tokio::test]
async fn u5_a_patch_of_a_shared_component_carries_the_changed_module_and_then_only_it() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    for route in ["app/_layout.tsx", "app/notes/index.tsx", "app/(info)/about.tsx"] {
        visit(&dev, &app, route, "c1").await;
    }
    let shared = "lib/shared.tsx";
    let text = app.read(shared);
    let mut ids_of_patches = Vec::new();
    for marker in ["U5_FIRST", "U5_SECOND"] {
        let file = app.write(shared, text.replace("MARKER_SHARED_COMPONENT", marker));
        let task = dev.change(&[update(file)]).await;
        output(&task);
        let patch = task
            .updates
            .iter()
            .find_map(|u| match u {
                ClientUpdate::Patch { client, patch } if client == "c1" => Some(patch.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no patch for c1: {:#?}", task.updates));
        assert!(patch.code.contains(marker), "{}", patch.code);
        dev.delivered(&patch.file).await;
        ids_of_patches.push(factory_ids(&patch.code));
    }
    let [first, second] = ids_of_patches.as_slice() else { unreachable!("two patches") };
    assert_eq!(first.len(), 2, "{first:#?}");
    assert!(first.iter().any(|id| id.ends_with(shared)) && first.iter().any(|id| id.contains("virtual:one-entry")), "{first:#?}");
    assert_eq!(second.len(), 1, "{second:#?}");
    assert!(second[0].ends_with(shared), "{second:#?}");
    dev.close().await.unwrap();
}

// Fix round 2. A failed task loads a module that our `load` hook never sees (a lazy proxy, a `data:` module, a helper
// of Oxc's runtime); the fix of the task loads it again as a new module. In the debug profile Rolldown checks that no
// load is marked complete twice.

/// The home page, which a page holds, imports `lib/x.ts`; one batch adds `import` and breaks `lib/x.ts`, and the next
/// batch fixes `lib/x.ts`. `addition` is the line that the batch adds to the home page, and `files` are written with it.
async fn a_failed_batch_then_its_fix(before: &[(&str, &str)], addition: &str, files: &[(&str, &str)]) {
    let app = App::new();
    for (file, text) in before {
        app.write(file, text);
    }
    app.write("lib/x.ts", "export const x = 1\n");
    let good = format!("import {{ x }} from '../lib/x'\n{}export const imported = [x]\n", app.read("app/index.tsx"));
    app.write("app/index.tsx", &good);
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let mut changes: Vec<FileChange> = files.iter().map(|(file, text)| create(app.write(file, text))).collect();
    changes.push(update(app.write("app/index.tsx", format!("{good}{addition}\n"))));
    let x = app.write("lib/x.ts", "export const x = (\n");
    changes.push(update(x.clone()));
    let task = dev.change(&changes).await;
    assert_eq!(
        errors(&task).iter().map(|e| (e.code.as_str(), e.file.as_deref())).collect::<Vec<_>>(),
        [("syntax_error", Some("lib/x.ts"))]
    );
    app.write("lib/x.ts", "export const x = 2\n");
    output(&dev.change(&[update(x)]).await);
    let index = app.write("app/index.tsx", format!("{good}{addition}\nexport const after = 3\n"));
    output(&dev.change(&[update(index)]).await);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn u3_a_new_dynamic_import_in_a_failed_batch_then_its_fix_builds() {
    a_failed_batch_then_its_fix(&[], "export const later = () => import('../lib/dyn')", &[("lib/dyn.ts", "export const d = 'U3_DYN'\n")])
        .await;
}

#[tokio::test]
async fn u3_a_data_url_module_in_a_failed_batch_then_its_fix_builds() {
    a_failed_batch_then_its_fix(&[], "import data from 'data:text/javascript,export default 1'\nexport const fromData = data", &[]).await;
}

#[tokio::test]
async fn u3_a_runtime_helper_in_a_failed_batch_then_its_fix_builds() {
    // A legacy decorator needs Oxc's helper `decorate`, a module that the build adds.
    a_failed_batch_then_its_fix(
        &[("tsconfig.json", "{\"compilerOptions\": {\"experimentalDecorators\": true}}\n")],
        "import { Decorated } from '../lib/decorated'\nexport const decorated = Decorated",
        &[("lib/decorated.ts", "const mark = (target: unknown) => target\n@mark\nexport class Decorated {}\n")],
    )
    .await;
}

/// A repeat visit does not wait for the engine's rebuild (ruling (b)); the marks of what that rebuild loads are cleared
/// only after it ended, by the next call. Each later task and visit builds in the debug profile. (The call runs in a
/// task of its own since fix round 3, so the rebuild can end before the caller resumes: the count of waits, not the
/// count of builds, shows that the call did not wait.)
#[tokio::test]
async fn u3_the_rebuild_after_a_visit_that_did_not_wait_leaves_no_mark() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let id = id_of(&app, "app/notes/[id].tsx");
    chunk(dev.lazy(&id, "c1").await);
    chunk(dev.lazy(&id, "c2").await);
    assert_eq!(dev.lazy_waits(), 1, "the repeat visit did not wait for the rebuild");
    for marker in ["U3_FIRST", "U3_SECOND"] {
        let note = app.write("app/notes/[id].tsx", original("app/notes/[id].tsx").replace("MARKER_NOTE_PAGE", marker));
        output(&dev.change(&[update(note)]).await);
        assert!(chunk(dev.lazy(&id, "c3").await).code.contains(marker));
    }
    dev.close().await.unwrap();
}

/// Ruling (b) of Task 2: a repeat visit of a route that is compiled in this session and did not change since does not
/// wait for the rebuild that the engine queues after the compile; a first visit and a visit after a change wait.
#[tokio::test]
async fn u3_a_repeat_visit_of_an_unchanged_route_does_not_wait_for_the_rebuild() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let id = id_of(&app, "app/notes/[id].tsx");
    let first = chunk(dev.lazy(&id, "c1").await);
    assert_eq!(dev.lazy_waits(), 1, "a first visit waits");
    // A second page (another client) opens the same route: it gets the chunk and the build's facts of the first visit.
    let ended = dev.builds_ended();
    let second = chunk(dev.lazy(&id, "c2").await);
    // The count of waits shows that the call did not wait. (Since fix round 3 the call runs in a task of its own, so the
    // rebuild can end before the caller resumes; the count of builds is no proof of that.)
    assert_eq!(dev.lazy_waits(), 1, "a repeat visit of an unchanged route does not wait");
    assert!(second.code.contains("MARKER_NOTE_PAGE"), "{}", second.code);
    assert_eq!(second.output.files.keys().collect::<Vec<_>>(), first.output.files.keys().collect::<Vec<_>>());
    assert_eq!(second.warnings, first.warnings);
    // The rebuild still runs: the next call waits for it, and its results belong to no call.
    let note = app.write("app/notes/[id].tsx", app.read("app/notes/[id].tsx").replace("MARKER_NOTE_PAGE", "U3_REVISITED"));
    let task = dev.change(&[update(note)]).await;
    output(&task);
    assert!(dev.builds_ended() >= ended + 2, "the queued rebuild and the task ended");
    // A visit after a change waits.
    let third = chunk(dev.lazy(&id, "c3").await);
    assert_eq!(dev.lazy_waits(), 2, "a visit after a change waits");
    assert!(third.code.contains("U3_REVISITED"), "{}", third.code);
    dev.close().await.unwrap();
}

/// Fix round 3, item 1: a repeat visit gives the output of the build as it is now, not the output of its first visit.
/// A first visit of another route between the two adds that route's stylesheet and files.
#[tokio::test]
async fn u3_a_repeat_visit_after_a_first_visit_of_another_route_has_the_current_output() {
    let app = App::new();
    let css = app.write("app/(info)/about.css", ".about { color: red }\n");
    app.write("app/(info)/about.tsx", format!("import './about.css'\n{}", app.read("app/(info)/about.tsx")));
    let (dev, _) = start(&app).await;
    let note = id_of(&app, "app/notes/[id].tsx");
    let first = chunk(dev.lazy(&note, "c1").await);
    assert!(!first.output.css_files.contains(&css), "{:?}", first.output.css_files);
    let about = chunk(dev.lazy(&id_of(&app, "app/(info)/about.tsx"), "c1").await);
    assert!(about.output.css_files.contains(&css), "{:?}", about.output.css_files);
    let again = chunk(dev.lazy(&note, "c2").await);
    assert_eq!(dev.lazy_waits(), 2, "the repeat visit does not wait (ruling (b))");
    assert!(again.output.css_files.contains(&css), "the repeat visit lost the stylesheet of about: {:?}", again.output.css_files);
    assert_eq!(again.output.files.keys().collect::<Vec<_>>(), about.output.files.keys().collect::<Vec<_>>());
    dev.close().await.unwrap();
}

/// Fix round 3, item 2: a route whose compile passes but whose rebuild fails (a missing export of app code) does not
/// stay in the build: a first visit of another route opens, and the route opens after its fix.
#[tokio::test]
async fn u3_a_route_whose_rebuild_fails_blocks_no_other_route_and_opens_after_its_fix() {
    let app = App::new();
    let about_text = app.read("app/(info)/about.tsx");
    app.write("app/(info)/about.tsx", format!("import {{ nope }} from '../../lib/shared'\nexport const n = nope\n{about_text}"));
    let (dev, _) = start(&app).await;
    let note = id_of(&app, "app/notes/[id].tsx");
    let about = id_of(&app, "app/(info)/about.tsx");
    chunk(dev.lazy(&note, "c1").await);
    let errors = failed(dev.lazy(&about, "c1").await);
    assert!(errors.iter().any(|e| e.code == "missing_export" && e.file.as_deref() == Some("app/(info)/about.tsx")), "{errors:#?}");
    chunk(dev.lazy(&note, "c2").await);
    let index = chunk(dev.lazy(&id_of(&app, "app/notes/index.tsx"), "c3").await);
    assert!(index.warnings.iter().all(|w| w.code != "missing_export"), "{:#?}", index.warnings);
    let fixed = app.write("app/(info)/about.tsx", about_text);
    output(&dev.change(&[update(fixed)]).await);
    assert!(chunk(dev.lazy(&about, "c4").await).code.contains("MARKER_ABOUT_PAGE"));
    dev.close().await.unwrap();
}

/// The bound of a test that would hang (as `HANG_GUARD` of `ferrobase_sync::test_support`): a failure, not a wait.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// Fix round 3, item 3: a `lazy` call whose future is dropped while its compile runs (a page that went away) does not
/// cancel the compile half way: the next change and the next visits build. The test holds the call's task after its
/// compile (`hold_lazy_ends`), drops the future when the compile ended (an event: the task of the call runs), and then
/// lets the task go on (final review, item 3: no time-out drops it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn u3_a_lazy_call_dropped_while_its_compile_runs_leaves_a_working_engine() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let note = id_of(&app, "app/notes/[id].tsx");
    let gate = dev.hold_lazy_ends().await;
    {
        let call = dev.lazy(&note, "c1");
        tokio::pin!(call);
        tokio::select! {
            biased;
            result = &mut call => panic!("the call ended while its end was held: {result:?}"),
            () = dev.lazy_compile_ended() => {}
        }
        // The future of the call is dropped here, while its task waits at the gate.
    }
    drop(gate);
    let after = tokio::time::timeout(HANG_GUARD, async {
        let index = app.write("app/index.tsx", home_page(&app, "U3_AFTER_CANCEL"));
        let task = dev.change(&[update(index)]).await;
        let again = dev.lazy(&note, "c1").await;
        let about = dev.lazy(&id_of(&app, "app/(info)/about.tsx"), "c1").await;
        (task, again, about)
    })
    .await;
    let (task, again, about) = after.expect("the engine hangs after the dropped call");
    assert!(text(output(&task), "assets/entry.js").contains("requestLazy("));
    assert!(chunk(again).code.contains("MARKER_NOTE_PAGE"));
    assert!(chunk(about).code.contains("MARKER_ABOUT_PAGE"));
    dev.close().await.unwrap();
}

/// Copies the directory `from` to `to` (real files, no links).
fn copy_dir(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from).follow_links(true).into_iter().map(Result::unwrap) {
        let target = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Fix round 3, item 4: with no `react-refresh` in the app, the refresh script takes the one beside `react-native`
/// itself, not the one beside `react-native-web` (the bundler's alias of `react-native` on the web).
#[tokio::test]
async fn u2_the_refresh_runtime_beside_react_native_is_found_without_the_alias() {
    let app = App::new().with_thirdparty();
    let modules = app.root.join("node_modules");
    std::fs::remove_file(modules.join("react-refresh")).unwrap();
    std::fs::remove_file(modules.join("react-native")).unwrap();
    let example = repo().join("example/node_modules");
    let native = modules.join("react-native");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::copy(example.join("react-native/package.json"), native.join("package.json")).unwrap();
    let beside = native.join("node_modules/react-refresh");
    copy_dir(&example.join("react-refresh"), &beside);
    let runtime = beside.join("runtime.js");
    let text = std::fs::read_to_string(&runtime).unwrap();
    std::fs::write(&runtime, format!("{text}\n// BESIDE_REACT_NATIVE\n")).unwrap();
    let (dev, _first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    let script = dev.refresh_script().expect("Fast Refresh is on with the runtime beside react-native");
    assert!(script.contains("// BESIDE_REACT_NATIVE"), "the refresh script has another runtime");
    dev.close().await.unwrap();
}

/// The call of the refresh script that puts the runtime into React's global hook.
const HOOK_CALL: &str = "RefreshRuntime.injectIntoGlobalHook(globalThis);";

/// Fact U2 as the blocker fix of Task 30 gives it (spec 22): the refresh runtime is out of the build. The entry has no
/// preamble and no code of `react-refresh`; the refresh script, which the dev page runs as a module before the entry,
/// puts the runtime into React's global hook. So no order of the chunks can start `react-dom` before the hook. The
/// browser test `a hot update after a full reload renders` proves what runs.
#[tokio::test]
async fn u2_the_refresh_runtime_is_out_of_the_entry_and_in_the_refresh_script() {
    let app = App::new();
    let (dev, first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    let entry = text(output(&first), "assets/entry.js");
    for gone in ["injectIntoGlobalHook", "ferrobase-preamble", "react-refresh/runtime.js"] {
        assert!(!entry.contains(gone), "the entry has {gone}");
    }
    let script = dev.refresh_script().expect("a build with Fast Refresh has a refresh script");
    assert!(script.contains(HOOK_CALL) && script.contains("globalThis.__ferrobase_refresh__ = RefreshRuntime;"), "{script}");
    dev.close().await.unwrap();
}

// Task 27: the dev footer and the refresh registrations (facts F2 and F3 of spec 4), on `e2e/fixture-dev`.

/// The marker that a test adds as the last line of a source file: the last statement of the source.
const LAST: &str = "globalThis.__LAST = 1";

/// The footer's call, as the output writes it.
const FOOTER_CALL: &str = "ferrobaseEnd()";

/// A copy of `e2e/fixture-dev` with the example's `node_modules`, `marked` files ending with the line [`LAST`],
/// started with `fast_refresh`; the client `c1` registered.
async fn fixture_dev(fast_refresh: bool, marked: &[&str]) -> (tempfile::TempDir, PathBuf, DevWeb, Task) {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("app");
    std::fs::create_dir_all(&root).unwrap();
    copy_app(&repo().join("e2e/fixture-dev"), &root);
    let root = root.canonicalize().unwrap();
    for file in marked {
        let path = root.join(file);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{text}{LAST}\n")).unwrap();
    }
    let (dev, first) = DevWeb::start(&root, DevOptions { fast_refresh, ..Default::default() }).await.unwrap();
    output(&first);
    dev.register_client("c1").await;
    (dir, root, dev, first)
}

/// The text of the module `id` in `code`: from its `registerFactory(` (a patch or a lazy chunk) or its
/// `createModuleHotContext(` (the first chunk, fact R9) to the start of the next module.
fn module_text<'a>(code: &'a str, id: &str) -> &'a str {
    let quoted = format!("\"{id}\"");
    for call in ["registerFactory(", "createModuleHotContext("] {
        let starts: Vec<usize> = code.match_indices(call).map(|(at, _)| at).collect();
        let Some(start) = starts.iter().copied().find(|at| code[at + call.len()..].trim_start().starts_with(&quoted)) else {
            continue;
        };
        let end = starts.iter().copied().find(|at| *at > start).unwrap_or(code.len());
        return &code[start..end];
    }
    panic!("no module {id} in the code")
}

/// In `text` (the code of one module): the last statement of the source ([`LAST`]), then the footer's call, then the
/// first `$RefreshReg$(` (facts F2 and F3).
fn assert_footer_order(text: &str) {
    let last = text.find(LAST).unwrap_or_else(|| panic!("no {LAST} in:\n{text}"));
    let footer = text.find(FOOTER_CALL).unwrap_or_else(|| panic!("no {FOOTER_CALL} in:\n{text}"));
    let registration = text.find("$RefreshReg$(").unwrap_or_else(|| panic!("no $RefreshReg$( in:\n{text}"));
    assert!(last < footer && footer < registration, "last {last}, footer {footer}, registration {registration}:\n{text}");
}

/// Fact F2: in the factory of a patch of `app/Counter.tsx`, the registrations of the refresh transform come after each
/// statement of the source, and the footer is between them.
#[tokio::test]
async fn f2_the_registrations_are_after_each_statement_of_the_source() {
    let (_dir, root, dev, _) = fixture_dev(true, &["app/Counter.tsx"]).await;
    visit_as_c1(&dev, "app/index.tsx").await;
    let counter = root.join("app/Counter.tsx");
    std::fs::write(&counter, std::fs::read_to_string(&counter).unwrap().replace("count:", "clicks:")).unwrap();
    let task = dev.change(&[update(counter)]).await;
    output(&task);
    let patch = patch_of_c1(&task);
    assert_footer_order(module_text(&patch.code, "app/Counter.tsx"));
    dev.close().await.unwrap();
}

/// Fact F3: the footer is the last statement before the registrations in a factory (the lazy chunk of the home page),
/// and in the first chunk (the entry of a plain build of `tests/fixture-dev-react`, whose component is in it).
#[tokio::test]
async fn f3_the_footer_is_the_last_statement_before_the_registrations_in_the_first_chunk_and_in_a_factory() {
    let (_dir, _root, dev, _) = fixture_dev(true, &["app/index.tsx"]).await;
    let lazy = visit_as_c1(&dev, "app/index.tsx").await;
    assert_footer_order(module_text(&lazy.code, "app/index.tsx"));
    dev.close().await.unwrap();

    let dir = ferrobase_testlog::private_tempdir();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-dev-react"), dir.path());
    let root = dir.path().canonicalize().unwrap();
    let (dev, first) =
        DevWeb::start_plain_for_tests(&root, "main.jsx", DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    let entry = text(output(&first), "assets/entry.js");
    assert_footer_order(module_text(&entry, "Comp.jsx"));
    dev.close().await.unwrap();
}

/// The footer is only in app and package source: no module of `node_modules` calls it, in the first chunk (which
/// carries `react-native-web` code) and in the lazy chunk of a route that alone imports a package (`deepmerge`: the
/// entry holds all of `react-native-web`, so no route brings a module of it that the page does not hold).
#[tokio::test]
async fn the_footer_is_only_in_app_and_package_source() {
    let (_dir, root, dev, first) = fixture_dev(true, &[]).await;
    std::fs::write(
        root.join("app/about.tsx"),
        "import deepmerge from 'deepmerge'\n\nexport default function About() {\n    return <p>{JSON.stringify(deepmerge({ a: 1 }, { b: 2 }))}</p>\n}\n",
    )
    .unwrap();
    let lazy = visit_as_c1(&dev, "app/about.tsx").await;
    let entry = text(output(&first), "assets/entry.js");
    for (name, code) in [("the entry", entry.as_str()), ("the lazy chunk", lazy.code.as_str())] {
        let ids = factory_ids(code).into_iter().chain(context_ids(code)).collect::<BTreeSet<_>>();
        let packages: Vec<&String> = ids.iter().filter(|id| id.contains("node_modules/")).collect();
        assert!(!packages.is_empty(), "{name} has no module of node_modules: {ids:#?}");
        for id in packages {
            assert!(!module_text(code, id).contains(FOOTER_CALL), "{name}: {id} has the footer");
        }
    }
    assert!(
        context_ids(&entry).iter().any(|id| id.contains("node_modules/react-native-web/")),
        "the entry carries no react-native-web code"
    );
    assert!(
        factory_ids(&lazy.code).iter().any(|id| id.contains("node_modules/deepmerge/")),
        "the lazy chunk carries no deepmerge code: {:#?}",
        factory_ids(&lazy.code)
    );
    assert!(module_text(&lazy.code, "app/about.tsx").contains(FOOTER_CALL), "app code has the footer");
    dev.close().await.unwrap();
}

/// The root layout has no footer (Task 31): One calls it as a function and keeps its first module, so a hot update
/// cannot reach it. With no footer it is no component module, so no boundary, and its change reloads the page (spec 11,
/// the table). Its registrations stay (they do nothing with no current module); a route beside it has the footer.
#[tokio::test]
async fn the_root_layout_has_no_footer() {
    let (_dir, _root, dev, _) = fixture_dev(true, &[]).await;
    let layout = visit_as_c1(&dev, "app/_layout.tsx").await;
    let text = module_text(&layout.code, "app/_layout.tsx");
    assert!(!text.contains(FOOTER_CALL), "the root layout has the footer:\n{text}");
    assert!(text.contains("$RefreshReg$("), "the root layout has no registration:\n{text}");
    let index = visit_as_c1(&dev, "app/index.tsx").await;
    assert!(module_text(&index.code, "app/index.tsx").contains(FOOTER_CALL), "a route has no footer");
    dev.close().await.unwrap();
}

/// With Fast Refresh off, the output has no refresh code: no registration, no footer, no preamble, no refresh script.
#[tokio::test]
async fn with_fast_refresh_off_the_output_has_no_refresh_code() {
    let (_dir, _root, dev, first) = fixture_dev(false, &[]).await;
    assert!(!dev.fast_refresh());
    assert!(dev.refresh_script().is_none(), "no Fast Refresh, no refresh script");
    let lazy = visit_as_c1(&dev, "app/index.tsx").await;
    let entry = text(output(&first), "assets/entry.js");
    for (name, code) in [("the entry", entry.as_str()), ("the lazy chunk", lazy.code.as_str())] {
        for refresh in ["$RefreshReg$(", FOOTER_CALL, "injectIntoGlobalHook(globalThis)", "ferrobase-preamble"] {
            assert!(!code.contains(refresh), "{name} has {refresh}");
        }
    }
    // The test of the test: with Fast Refresh on, the same build has each of them.
    let (_dir, _root, on, first) = fixture_dev(true, &[]).await;
    assert!(on.fast_refresh());
    let lazy = visit_as_c1(&on, "app/index.tsx").await;
    let entry = text(output(&first), "assets/entry.js");
    // The runtime and the hook are in the refresh script now, not in the entry (the blocker fix of Task 30).
    assert!(on.refresh_script().is_some_and(|script| script.contains("injectIntoGlobalHook(globalThis)")), "no refresh script");
    assert!(!entry.contains("injectIntoGlobalHook") && !entry.contains("ferrobase-preamble"), "the entry has the preamble");
    assert!(lazy.code.contains("$RefreshReg$(") && lazy.code.contains(FOOTER_CALL), "the lazy chunk has the registrations");
    dev.close().await.unwrap();
    on.close().await.unwrap();
}

/// The footer moves no source position: the map of a patch of a module with the footer (`lib/label.ts`, which React
/// Compiler leaves as it is) gives the line of the source for a marker, as Task 7's test gives it.
#[tokio::test]
async fn the_footer_does_not_move_a_source_position() {
    let (_dir, root, dev, _) = fixture_dev(true, &[]).await;
    visit_as_c1(&dev, "app/index.tsx").await;
    let label = root.join("lib/label.ts");
    let text = "export const label = (): string => {\n    if (Math.random() < 0) {\n        throw new Error('F_THROW')\n    }\n    return 'LABEL_TWO'\n}\n";
    std::fs::write(&label, text).unwrap();
    let task = dev.change(&[update(label)]).await;
    output(&task);
    let patch = patch_of_c1(&task);
    assert!(module_text(&patch.code, "lib/label.ts").contains(FOOTER_CALL), "the module has the footer:\n{}", patch.code);
    let (place, sources) = u9_place(&patch.code, patch.map.as_deref(), "F_THROW");
    assert_eq!(place, Some(("lib/label.ts".to_string(), 3)));
    assert_relative(&sources);
    dev.close().await.unwrap();
}

/// The page `c1` opens the route `file`.
async fn visit_as_c1(dev: &DevWeb, file: &str) -> LazyChunk {
    let lazy = chunk(dev.lazy(&format!("{file}?rolldown-lazy=1"), "c1").await);
    dev.delivered(&lazy.file).await;
    lazy
}

/// The patch of the page `c1` in `task`.
fn patch_of_c1(task: &Task) -> ferrobase_build::dev::Patch {
    task.updates
        .iter()
        .find_map(|u| match u {
            ClientUpdate::Patch { client, patch } if client == "c1" => Some(patch.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no patch for c1: {:#?}", task.updates))
}

/// The module ids of the first argument of each `createModuleHotContext(` (the modules of a first chunk, fact R9).
fn context_ids(code: &str) -> Vec<String> {
    code.split("createModuleHotContext(")
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start();
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let rest = &rest[1..];
            rest.find(quote).map(|end| rest[..end].to_string())
        })
        .collect()
}

/// Fact U6 (spec 22): a task runs the plugin's `transform` hook only for the changed module. The routes are lazy (U3),
/// so the first build holds no route: a page opens the home page first, and the home page imports the changed file.
#[tokio::test]
async fn u6_a_task_transforms_only_the_changed_module() {
    let app = App::new();
    let shared = app.write("lib/u6.ts", "export const u6 = 'U6_FIRST'\n");
    app.write("app/index.tsx", format!("import {{ u6 }} from '../lib/u6'\n{}export const u6Text = u6\n", app.read("app/index.tsx")));
    let (dev, first) = start(&app).await;
    output(&first);
    assert!(first.transformed.len() > 10, "{:#?}", first.transformed);
    assert!(first.transformed.iter().all(|m| !m.starts_with("app/") && m != "lib/u6.ts"), "{:#?}", first.transformed);
    visit(&dev, &app, "app/index.tsx", "c1").await;
    std::fs::write(&shared, "export const u6 = 'U6_SECOND'\n").unwrap();
    let task = dev.change(&[update(shared)]).await;
    output(&task);
    assert_eq!(task.transformed, ["lib/u6.ts"]);
    dev.close().await.unwrap();
}

/// The files below `<cache>/react-compiler`.
fn cache_files(cache: &Path) -> usize {
    walkdir::WalkDir::new(cache.join("react-compiler")).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).count()
}

/// Fact U6 (spec 22): the React Compiler counts of a task are of that task, and the cache works across engines.
/// The first build holds no route (U3), so it compiles no app file; a page opens `app/memo.tsx` first.
#[tokio::test]
async fn u6_the_compiler_counts_are_of_the_task() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("app");
    std::fs::create_dir_all(&root).unwrap();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler"), &root);
    let root = root.canonicalize().unwrap();
    let cache = dir.path().join("cache");
    let options = || DevOptions { cache: Some(cache.clone()), ..Default::default() };
    let memo = root.join("app/memo.tsx");
    let original = std::fs::read_to_string(&memo).unwrap();
    let changed = original.replace("compiled report", "compiled report U6");
    assert_ne!(changed, original);
    let memo_id = "app/memo.tsx?rolldown-lazy=1".to_string();

    let (dev, first) = DevWeb::start(&root, options()).await.unwrap();
    output(&first);
    assert_eq!(first.react_compiler.state, "on");
    assert_eq!((first.react_compiler.compiled_files, first.react_compiler.cache_misses), (0, 0), "{:#?}", first.react_compiler);
    let lazy = chunk(dev.lazy(&memo_id, "c1").await);
    dev.delivered(&lazy.file).await;
    let before = cache_files(&cache);
    assert!(before >= 1, "the visit compiled app/memo.tsx into the cache");
    std::fs::write(&memo, &changed).unwrap();
    let task = dev.change(&[update(memo.clone())]).await;
    output(&task);
    assert_eq!(task.transformed, ["app/memo.tsx"]);
    let report = &task.react_compiler;
    assert_eq!((report.compiled_files, report.cache_misses, report.cache_hits), (1, 1, 0), "{report:#?}");
    assert_eq!(cache_files(&cache), before + 1, "the task wrote one cache file");
    dev.close().await.unwrap();

    // A new engine on the same cache: the file goes back to the text of the first visit, whose result is in the cache.
    let (dev, first) = DevWeb::start(&root, options()).await.unwrap();
    output(&first);
    let lazy = chunk(dev.lazy(&memo_id, "c1").await);
    dev.delivered(&lazy.file).await;
    let before = cache_files(&cache);
    std::fs::write(&memo, &original).unwrap();
    let task = dev.change(&[update(memo)]).await;
    output(&task);
    let report = &task.react_compiler;
    assert_eq!((report.compiled_files, report.cache_hits, report.cache_misses), (1, 1, 0), "{report:#?}");
    assert_eq!(cache_files(&cache), before, "a hit writes no cache file");
    dev.close().await.unwrap();
}

/// The text of `app/memo.tsx` for U9: a component that React Compiler compiles, with `throw new Error('U9_THROW')` on
/// line 12. `label` changes the text of line 7 only, so the line of the throw stays.
fn u9_memo(label: &str) -> String {
    [
        "import { useState } from 'react'",
        "import { Pressable, Text } from 'react-native'",
        "",
        "export default function Memo() {",
        "    const [n, setN] = useState(0)",
        "    const next = () => setN(n + 1)",
        &format!("    const label = `{label} ${{n}}`"),
        "    if (n > 1000) {",
        "        setN(0)",
        "    }",
        "    if (n < 0) {",
        "        throw new Error('U9_THROW')",
        "    }",
        "    return (",
        "        <Pressable onPress={next}>",
        "            <Text>{label}</Text>",
        "        </Pressable>",
        "    )",
        "}",
        "",
    ]
    .join("\n")
}

/// A copy of `tests/fixture-react-compiler` with the U9 text of `app/memo.tsx`, started with Fast Refresh (so the dev
/// footer is in the chain): the engine, the app root and the proxy id of the route.
async fn u9_start() -> (tempfile::TempDir, PathBuf, DevWeb, String) {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("app");
    std::fs::create_dir_all(&root).unwrap();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler"), &root);
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("app/memo.tsx"), u9_memo("count")).unwrap();
    let (dev, first) = DevWeb::start(&root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    output(&first);
    let id = "app/memo.tsx?rolldown-lazy=1".to_string();
    (dir, root, dev, id)
}

/// The source and line (from 1, as an editor counts lines) that `map` gives for the `throw` on the first line of `code`
/// that holds `needle`; and the sources of the map.
fn u9_place(code: &str, map: Option<&str>, needle: &str) -> (Option<(String, u32)>, Vec<String>) {
    let map = oxc_sourcemap::SourceMap::from_json_string(map.expect("the code has a source map")).unwrap();
    let (line, text) = code.lines().enumerate().find(|(_, text)| text.contains(needle)).expect("the code has the throw");
    let column = text.find("throw").expect("the line has the throw");
    let table = map.generate_lookup_table();
    let place = map
        .lookup_token_approx(&table, u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
        .and_then(|token| Some((map.get_source(token.get_source_id()?)?.to_string(), token.get_src_line() + 1)));
    (place, map.get_sources().map(ToString::to_string).collect())
}

/// The throw of `u9_memo` as the output writes it.
const MEMO_THROW: &str = "\"U9_THROW\"";

/// The memo cache of the compiled `Memo` (7 slots), as the dev output calls `c` of `react/compiler-runtime`.
const COMPILED: &str = ".c)(7)";

/// Each source of a map is a name relative to the app or a virtual name: none is absolute or starts with `..`.
fn assert_relative(sources: &[String]) {
    assert!(sources.iter().all(|s| !s.starts_with('/') && !s.starts_with("..")), "{sources:#?}");
}

/// Fact U9 (spec 22): the map of a lazy chunk gives the line of the source of a compiled component.
#[tokio::test]
async fn u9_a_lazy_chunk_maps_the_same_way() {
    let (_dir, _root, dev, id) = u9_start().await;
    let lazy = chunk(dev.lazy(&id, "c1").await);
    assert!(lazy.code.contains(COMPILED), "the component is not compiled:\n{}", lazy.code);
    let (place, sources) = u9_place(&lazy.code, lazy.map.as_deref(), MEMO_THROW);
    assert_eq!(place, Some(("app/memo.tsx".to_string(), 12)));
    assert_relative(&sources);
    dev.close().await.unwrap();
}

/// Fact U9 (spec 22), for a source module that React Compiler leaves as it is: the dev footer is then added with no
/// map of the compiler. The lazy chunk and a patch of `lib/u9.ts` map its throw to line 4.
#[tokio::test]
async fn u9_a_module_that_the_compiler_leaves_maps_the_same_way() {
    let text = |marker: &str| {
        [
            "// U9: a module with no component.",
            "export function u9(n: number): number {",
            "    if (n < 0) {",
            &format!("        throw new Error('U9_THROW {marker}')"),
            "    }",
            "    return n + 1",
            "}",
            "",
        ]
        .join("\n")
    };
    let (_dir, root, dev, id) = u9_start().await;
    let module = root.join("lib/u9.ts");
    std::fs::write(&module, text("first")).unwrap();
    let memo = root.join("app/memo.tsx");
    std::fs::write(&memo, format!("import {{ u9 }} from '../lib/u9'\nexport const u9n = u9(1)\n{}", u9_memo("count"))).unwrap();
    dev.register_client("c1").await;
    let lazy = chunk(dev.lazy(&id, "c1").await);
    dev.delivered(&lazy.file).await;
    let (place, sources) = u9_place(&lazy.code, lazy.map.as_deref(), "U9_THROW first");
    assert_eq!(place, Some(("lib/u9.ts".to_string(), 4)));
    assert_relative(&sources);
    std::fs::write(&module, text("second")).unwrap();
    let task = dev.change(&[update(module)]).await;
    output(&task);
    let patch = task
        .updates
        .iter()
        .find_map(|u| match u {
            ClientUpdate::Patch { client, patch } if client == "c1" => Some(patch.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no patch for c1: {:#?}", task.updates));
    let (place, sources) = u9_place(&patch.code, patch.map.as_deref(), "U9_THROW second");
    assert_eq!(place, Some(("lib/u9.ts".to_string(), 4)));
    assert_relative(&sources);
    dev.close().await.unwrap();
}

/// Fact U9 (spec 22): the map of a patch gives the line of the source of a compiled component.
#[tokio::test]
async fn u9_a_patch_maps_a_line_of_a_compiled_component_to_its_source_line() {
    let (_dir, root, dev, id) = u9_start().await;
    dev.register_client("c1").await;
    let lazy = chunk(dev.lazy(&id, "c1").await);
    dev.delivered(&lazy.file).await;
    let memo = root.join("app/memo.tsx");
    std::fs::write(&memo, u9_memo("clicks")).unwrap();
    let task = dev.change(&[update(memo)]).await;
    output(&task);
    assert_eq!(task.react_compiler.compiled_files, 1, "{:#?}", task.react_compiler);
    let patch = task
        .updates
        .iter()
        .find_map(|u| match u {
            ClientUpdate::Patch { client, patch } if client == "c1" => Some(patch.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no patch for c1: {:#?}", task.updates));
    assert!(patch.code.contains(COMPILED) && patch.code.contains("clicks"), "{}", patch.code);
    let (place, sources) = u9_place(&patch.code, patch.map.as_deref(), MEMO_THROW);
    assert_eq!(place, Some(("app/memo.tsx".to_string(), 12)));
    assert_relative(&sources);
    dev.close().await.unwrap();
}

/// The sources of `map` that at least one mapping names.
fn mapped_sources(map: &str) -> BTreeSet<String> {
    let map = oxc_sourcemap::SourceMap::from_json_string(map).unwrap();
    map.get_tokens().filter_map(|token| map.get_source(token.get_source_id()?)).map(ToString::to_string).collect()
}

/// The sources that have mappings in the dev build of the app at `root`, when a page opens every route: the maps of
/// the first build and of each lazy chunk.
async fn mapped_sources_of(root: &Path) -> BTreeSet<String> {
    let (dev, first) = DevWeb::start(root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    let mut found = BTreeSet::new();
    for (name, bytes) in &output(&first).files {
        if name.ends_with(".map") {
            found.extend(mapped_sources(std::str::from_utf8(bytes).unwrap()));
        }
    }
    dev.register_client("c1").await;
    for id in dev.lazy_ids() {
        let lazy = chunk(dev.lazy(&id, "c1").await);
        dev.delivered(&lazy.file).await;
        found.extend(mapped_sources(lazy.map.as_deref().expect("a lazy chunk has a map")));
    }
    dev.close().await.unwrap();
    found
}

/// Group 3 fixes, item 4: a module that the plugin changes after its last line, or in place with no change of a line
/// (One's server-only module, the export that react-native-web lacks), keeps its mappings. An omitted map is a broken
/// map for Rolldown, and the module then had no mappings.
#[tokio::test]
async fn u9_a_dependency_that_the_plugin_patches_keeps_its_mappings() {
    let app = App::new().with_thirdparty();
    // A module that a patch of the web build (`depfix`, react-native-maps) changes: `context!:` becomes `declare context:`.
    app.write("node_modules/react-native-maps/package.json", "{\"name\": \"react-native-maps\", \"main\": \"src/MapView.tsx\"}");
    app.write(
        "node_modules/react-native-maps/src/MapView.tsx",
        "export class MapView {\n  context!: unknown\n  render(): number {\n    throw new Error('G3_MAPS')\n  }\n}\n",
    );
    app.write(
        "app/index.tsx",
        format!("import {{ MapView }} from 'react-native-maps'\n{}export const maps = MapView\n", app.read("app/index.tsx")),
    );
    let found = mapped_sources_of(&app.root).await;
    let module = "node_modules/one/dist/esm/vite/one-server-only.mjs";
    assert!(found.iter().any(|source| source.ends_with(module)), "{module} has no mapping: {found:#?}");

    let (dev, _) = start(&app).await;
    let home = chunk(dev.lazy(&id_of(&app, "app/index.tsx"), "c1").await);
    assert!(home.code.contains("G3_MAPS"), "the patched module is not in the chunk");
    let (place, _) = u9_place(&home.code, home.map.as_deref(), "G3_MAPS");
    assert_eq!(place, Some(("node_modules/react-native-maps/src/MapView.tsx".to_string(), 4)));
    dev.close().await.unwrap();
}

/// Copies `from` to `to`, with no `node_modules` directory.
fn copy_tree(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Group 3 fixes, item 4: the config module of uniwind, which the plugin gives a suffix, keeps its mappings. The app
/// is `tests/fixture-uniwind` as a whole One app, as `tests/tailwind.rs` (`one_app`) makes it: the example's
/// `node_modules`, a copy of uniwind, and links to tailwindcss and culori.
#[tokio::test]
async fn u9_the_config_module_of_uniwind_keeps_its_mappings() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    copy_tree(&fixture, &app);
    let modules = app.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(repo().join("example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    copy_tree(&fixture.join("node_modules/uniwind"), &modules.join("uniwind"));
    for name in ["tailwindcss", "culori"] {
        std::os::unix::fs::symlink(fixture.join("node_modules").join(name), modules.join(name)).unwrap();
    }
    let found = mapped_sources_of(&app.canonicalize().unwrap()).await;
    assert!(found.iter().any(|source| source.ends_with("uniwind/dist/module/core/config/config.js")), "{found:#?}");
}

// A rename of an imported module (review of Task 1; the test of Task 9, made to pass by Task 12): one batch of a
// delete and a create, as the file watcher gives an editor rename or a `git checkout`. The dev build gives what
// `ferrobase build` gives.

/// The diagnostics of one build: each error, of any code (empty when it builds), and the warnings with the code
/// `missing_export` or `import_is_undefined`; each list sorted.
type Diagnostics = (Vec<Diagnostic>, Vec<Diagnostic>);

fn sorted(mut found: Vec<Diagnostic>) -> Vec<Diagnostic> {
    found.sort_by(|a, b| (&a.file, a.line, a.column, &a.code, &a.message).cmp(&(&b.file, b.line, b.column, &b.code, &b.message)));
    found
}

/// The diagnostics of `ferrobase build` for `app`: each error of any code.
async fn production_of_all(app: &App) -> Diagnostics {
    let out = ferrobase_testlog::private_tempdir();
    let options = ferrobase_build::BuildOptions { minify: false, ..Default::default() };
    match ferrobase_build::build_web_with_report(&app.root, &out.path().join("web"), &options).await {
        Ok(built) => (Vec::new(), of_exports(&built.warnings)),
        Err(failed) => (sorted(failed.error.diagnostics()), of_exports(&failed.warnings)),
    }
}

/// The diagnostics of a task of the dev build.
fn development_of_task(task: &Task) -> Diagnostics {
    (task.build.as_ref().err().map_or_else(Vec::new, |errors| sorted(errors.clone())), of_exports(&task.warnings))
}

/// The missing export of `nope` at `lib/x.ts:1:10` that `ferrobase build` gives when `lib/y.tsx` lacks it.
fn nope_not_in_y_tsx() -> Diagnostic {
    Diagnostic {
        code: "missing_export".into(),
        message: "\"nope\" is not exported by \"lib/y.tsx\", imported by \"lib/x.ts\".".into(),
        file: Some("lib/x.ts".into()),
        line: Some(1),
        column: Some(10),
    }
}

/// One step of a case: it changes the files and gives the batch of the watcher.
type RenameStep = fn(&App) -> Vec<FileChange>;

/// An editor rename or a git checkout of `lib/y.ts` to `lib/y.tsx` with the text `y_tsx`: one batch of a delete and a
/// create.
fn rename_y(app: &App, y_tsx: &str) -> Vec<FileChange> {
    let old = app.root.join("lib/y.ts");
    std::fs::remove_file(&old).unwrap();
    vec![FileChange { path: old, kind: ChangeKind::Delete }, create(app.write("lib/y.tsx", y_tsx))]
}

/// A change of the root layout, which does not touch the modules of the rename. Each call adds one `_` to the marker
/// of the layout, so each call gives other text.
fn touch_layout(app: &App) -> Vec<FileChange> {
    let text = app.read("app/_layout.tsx").replace("MARKER_ROOT_LAYOUT", "MARKER_ROOT_LAYOUT_");
    vec![update(app.write("app/_layout.tsx", text))]
}

fn touch_importer(app: &App) -> Vec<FileChange> {
    vec![update(app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope + 1\n"))]
}

/// Starts on `lib/y.ts` with `yes` and `nope`, `lib/x.ts` that imports `nope` from `./y`, and a home page that imports
/// `x`; a page opens the home page; then each step is one task. After each task, `ferrobase build` of the files as
/// they are then must give `expected` (so that a pass cannot come from two builds that both did nothing), and the
/// task must give the same. Returns each difference, by the name of the case and the number of the step.
async fn rename_differences(case: &str, steps: &[RenameStep], expected: &[Diagnostics]) -> Vec<String> {
    let app = App::new();
    app.write("lib/y.ts", "export const yes = 1\nexport const nope = 2\n");
    app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n");
    app.write("app/index.tsx", format!("import {{ x }} from '../lib/x'\n{}export const imported = [x]\n", app.read("app/index.tsx")));
    let (dev, first) = start(&app).await;
    assert!(first.build.is_ok(), "{case}: the first build failed: {:#?}", first.build);
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let mut found = Vec::new();
    for (number, (step, expected)) in steps.iter().zip(expected).enumerate() {
        let task = dev.change(&step(&app)).await;
        let production = production_of_all(&app).await;
        assert_eq!(&production, expected, "{case}: production after step {}", number + 1);
        let development = development_of_task(&task);
        if development != production {
            found.push(format!("{case}, step {}:\n  dev mode:   {development:?}\n  production: {production:?}", number + 1));
        }
    }
    dev.close().await.unwrap();
    found
}

/// Review of Task 1, inputs i3, i8 and i9. Each case runs, and the test gives every difference.
#[tokio::test]
async fn a_rename_of_an_imported_module_is_as_production() {
    let broken = (vec![nope_not_in_y_tsx()], Vec::new());
    let builds: Diagnostics = (Vec::new(), Vec::new());
    let mut found = Vec::new();
    // i3: the new module lacks `nope`.
    found.extend(rename_differences("i3", &[|app| rename_y(app, "export const yes = 1\n")], std::slice::from_ref(&broken)).await);
    // i8: the new module has `nope`; then a change of the layout; then a change of the importer.
    found.extend(
        rename_differences(
            "i8",
            &[|app| rename_y(app, "export const yes = 1\nexport const nope = 2\n"), touch_layout, touch_importer],
            &[builds.clone(), builds.clone(), builds],
        )
        .await,
    );
    // i9: the rename of i3; then two changes of the layout.
    found.extend(
        rename_differences(
            "i9",
            &[|app| rename_y(app, "export const yes = 1\n"), touch_layout, touch_layout],
            &[broken.clone(), broken.clone(), broken],
        )
        .await,
    );
    assert!(found.is_empty(), "dev mode differs from production:\n{}", found.join("\n"));
}
