//! The red test of Task 12 (plan `docs/plans/2026-12-07-build-5d-web-dev.md`, Task 9 and Task 12): a rename of an
//! imported module is one batch of a delete and a create (the file watcher gives it so: an editor rename, a git
//! checkout). The dev build must then give what `ferrobase build` gives.
//!
//! This test fails now: `DevWeb::change` gives `unresolved_entry` ("Cannot resolve entry module lib/y.ts.") for the
//! batch. The fix belongs to `DevWeb` (`src/dev.rs`), which Task 12 owns. Until then, `Cargo.toml` declares this
//! target with `test = false`, so `cargo test` does not build or run it. Run it with
//! `cargo test -p ferrobase-build --test dev_rename`. Task 12 does not start its stage until it passes; then Task 12
//! moves the test into `tests/dev_facts.rs` and removes this file and its `[[test]]` table.
use std::path::{Path, PathBuf};

use ferrobase_build::Diagnostic;
use ferrobase_build::dev::{ChangeKind, DevOptions, DevWeb, FileChange, LazyError, Task};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// A copy of `tests/fixture-routes` (no `node_modules`) in a temporary directory, by its canonical path, with a link
/// `node_modules` to the example app's.
struct App {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl App {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes");
        for entry in walkdir::WalkDir::new(&fixture).into_iter().filter_map(Result::ok) {
            let relative = entry.path().strip_prefix(&fixture).unwrap();
            if relative.components().any(|c| c.as_os_str() == "node_modules") {
                continue;
            }
            let target = dir.path().join(relative);
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
        std::os::unix::fs::symlink(repo().join("example/node_modules"), dir.path().join("node_modules")).unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }

    /// Writes `text` to the file `relative` and returns its path.
    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.root.join(relative)).unwrap()
    }
}

fn update(path: PathBuf) -> FileChange {
    FileChange { path, kind: ChangeKind::Update }
}

fn create(path: PathBuf) -> FileChange {
    FileChange { path, kind: ChangeKind::Create }
}

/// The diagnostics of one build: each error, of any code (empty when it builds), and the warnings with the code
/// `missing_export` or `import_is_undefined`; each list sorted.
type Diagnostics = (Vec<Diagnostic>, Vec<Diagnostic>);

fn sorted(mut found: Vec<Diagnostic>) -> Vec<Diagnostic> {
    found.sort_by(|a, b| (&a.file, a.line, a.column, &a.code, &a.message).cmp(&(&b.file, b.line, b.column, &b.code, &b.message)));
    found
}

fn of_exports(found: &[Diagnostic]) -> Vec<Diagnostic> {
    sorted(found.iter().filter(|d| matches!(d.code.as_str(), "missing_export" | "import_is_undefined")).cloned().collect())
}

/// The diagnostics of `ferrobase build` for `app`.
async fn production(app: &App) -> Diagnostics {
    let out = tempfile::tempdir().unwrap();
    let options = ferrobase_build::BuildOptions { minify: false, ..Default::default() };
    match ferrobase_build::build_web_with_report(&app.root, &out.path().join("web"), &options).await {
        Ok(built) => (Vec::new(), of_exports(&built.warnings)),
        Err(failed) => (sorted(failed.error.diagnostics()), of_exports(&failed.warnings)),
    }
}

/// The diagnostics of a task of the dev build.
fn development(task: &Task) -> Diagnostics {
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
type Step = fn(&App) -> Vec<FileChange>;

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
    vec![update(app.write("app/_layout.tsx", &text))]
}

fn touch_importer(app: &App) -> Vec<FileChange> {
    vec![update(app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope + 1\n"))]
}

/// Starts on `lib/y.ts` with `yes` and `nope`, `lib/x.ts` that imports `nope` from `./y`, and a home page that imports
/// `x`; a page opens the home page; then each step is one task. After each task, `ferrobase build` of the files as
/// they are then must give `expected` (so that a pass cannot come from two builds that both did nothing), and the
/// task must give the same. Returns each difference, by the name of the case and the number of the step.
async fn differences(case: &str, steps: &[Step], expected: &[Diagnostics]) -> Vec<String> {
    let app = App::new();
    app.write("lib/y.ts", "export const yes = 1\nexport const nope = 2\n");
    app.write("lib/x.ts", "import { nope } from './y'\nexport const x = nope\n");
    app.write("app/index.tsx", &format!("import {{ x }} from '../lib/x'\n{}export const imported = [x]\n", app.read("app/index.tsx")));
    let (dev, first) = DevWeb::start(&app.root, DevOptions::default()).await.unwrap();
    assert!(first.build.is_ok(), "{case}: the first build failed: {:#?}", first.build);
    dev.register_client("c1").await;
    let home = match dev.lazy(&format!("{}/app/index.tsx?rolldown-lazy=1", app.root.display()), "c1").await {
        Ok(chunk) => chunk,
        Err(LazyError::Failed(errors)) => panic!("{case}: the home page failed: {errors:#?}"),
        Err(LazyError::Unknown) => panic!("{case}: the home page is a lazy route"),
    };
    dev.delivered(&home.file).await;
    let mut found = Vec::new();
    for (number, (step, expected)) in steps.iter().zip(expected).enumerate() {
        let task = dev.change(&step(&app)).await;
        let production = production(&app).await;
        assert_eq!(&production, expected, "{case}: production after step {}", number + 1);
        let development = development(&task);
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
    found.extend(differences("i3", &[|app| rename_y(app, "export const yes = 1\n")], std::slice::from_ref(&broken)).await);
    // i8: the new module has `nope`; then a change of the layout; then a change of the importer.
    found.extend(
        differences(
            "i8",
            &[|app| rename_y(app, "export const yes = 1\nexport const nope = 2\n"), touch_layout, touch_importer],
            &[builds.clone(), builds.clone(), builds],
        )
        .await,
    );
    // i9: the rename of i3; then two changes of the layout.
    found.extend(
        differences(
            "i9",
            &[|app| rename_y(app, "export const yes = 1\n"), touch_layout, touch_layout],
            &[broken.clone(), broken.clone(), broken],
        )
        .await,
    );
    assert!(found.is_empty(), "dev mode differs from production:\n{}", found.join("\n"));
}
