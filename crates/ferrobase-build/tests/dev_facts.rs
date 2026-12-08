//! Facts about `rolldown_dev` that the design of web dev mode depends on
//! (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 22). An upgrade that changes one of them fails here.
//!
//! U4: the web plugin of the product runs under the dev engine of `rolldown_dev`: the virtual entry, the CSS stub
//! modules, the assets, the env report of each task, and one run with shims in which a missing export of app code is
//! still an error.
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
    let found = errors(&task);
    assert!(found.iter().any(|e| e.code == "missing_export" && e.file.as_deref() == Some("lib/x.ts")), "{found:#?}");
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
