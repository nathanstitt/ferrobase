//! `DevWeb`, the web engine of `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 9 and
//! 10): its tasks, its clients, the observer client that says what a page would get, and its lazy compiles.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{
    ChangeKind, ClientUpdate, DevOptions, DevOutput, DevWeb, FileChange, LazyChunk, LazyError, OBSERVER, PageChange, Patch, Task,
};
use ferrobase_build::{Diagnostic, MissingSet};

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
        Self::with_prefix(".tmp")
    }

    /// As `new`, in a directory whose name starts with `prefix`.
    fn with_prefix(prefix: &str) -> Self {
        let dir = ferrobase_testlog::private_tempdir_with_prefix(prefix);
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

    /// Writes `bytes` to the file `relative` and returns its path.
    fn write(&self, relative: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.root.join(relative)).unwrap()
    }

    /// The proxy id of the lazy route `file` as a page sees it: relative to the app (D31).
    fn id_of(&self, file: &str) -> String {
        format!("{file}?rolldown-lazy=1")
    }
}

fn change(path: PathBuf, kind: ChangeKind) -> FileChange {
    FileChange { path, kind }
}

fn update(path: PathBuf) -> FileChange {
    change(path, ChangeKind::Update)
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

async fn start(app: &App) -> DevWeb {
    let (dev, first) = DevWeb::start(&app.root, DevOptions::default()).await.unwrap();
    output(&first);
    dev
}

/// The one patch of `task`, for the client `client`.
fn patch_of<'a>(task: &'a Task, client: &str) -> &'a Patch {
    match task.updates.as_slice() {
        [ClientUpdate::Patch { client: to, patch }] if to == client => patch,
        updates => panic!("one patch for {client}: {updates:#?}"),
    }
}

/// What a page does when it opens the route `file`: it asks for the lazy chunk and runs it. The chunk must build.
async fn visit(dev: &DevWeb, app: &App, file: &str, client: &str) -> LazyChunk {
    let lazy = match dev.lazy(&app.id_of(file), client).await {
        Ok(chunk) => chunk,
        Err(error) => panic!("the lazy compile of {file} failed: {error:#?}"),
    };
    dev.delivered(&lazy.file).await;
    lazy
}

/// The home page with `MARKER_HOME_PAGE` replaced by `marker`.
fn home_page(app: &App, marker: &str) -> String {
    app.read("app/index.tsx").replace("MARKER_HOME_PAGE", marker)
}

/// A page holds the home page; a syntax error, then a fix; then the same error again, and a fix with the bytes from
/// before the error: the engine gives a patch, not `Noop`, because the page shows the error (spec 10, the exception
/// after a failed batch).
#[tokio::test]
async fn a_syntax_error_then_its_fix() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let good = home_page(&app, "ENGINE_FIXED");
    let index = app.write("app/index.tsx", "export default function (");
    let task = dev.change(&[update(index.clone())]).await;
    let [error] = errors(&task) else { panic!("one error: {:#?}", task.build.as_ref().err()) };
    assert_eq!((error.code.as_str(), error.file.as_deref()), ("syntax_error", Some("app/index.tsx")), "{error:#?}");
    assert!(error.line.is_some() && error.column.is_some(), "{error:#?}");

    app.write("app/index.tsx", &good);
    let task = dev.change(&[update(index.clone())]).await;
    output(&task);
    let patch = patch_of(&task, "c1");
    assert!(patch.code.contains("ENGINE_FIXED"), "{}", patch.code);
    dev.delivered(&patch.file.clone()).await;
    assert_eq!(task.page_change, PageChange::Code);

    app.write("app/index.tsx", "export default function (");
    let task = dev.change(&[update(index.clone())]).await;
    errors(&task);
    app.write("app/index.tsx", &good);
    let task = dev.change(&[update(index)]).await;
    output(&task);
    let patch = patch_of(&task, "c1");
    assert!(patch.code.contains("ENGINE_FIXED"), "{}", patch.code);
    assert_eq!(task.page_change, PageChange::Code);
    dev.close().await.unwrap();
}

/// Makes `node_modules` of `app` a directory of links to each entry of the example's, with a copy of the package
/// `name` in place of its link, and returns the directory of the copy.
fn own_package(app: &App, name: &str) -> PathBuf {
    let (modules, example) = modules_of_links(app, name);
    let package = example.join(name).canonicalize().unwrap();
    for entry in walkdir::WalkDir::new(&package).into_iter().filter_map(Result::ok) {
        let target = modules.join(name).join(entry.path().strip_prefix(&package).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    modules.join(name)
}

/// Makes `node_modules` of `app` a directory of links to each entry of the example's but `except`; returns it and the
/// example's `node_modules`.
fn modules_of_links(app: &App, except: &str) -> (PathBuf, PathBuf) {
    let modules = app.root.join("node_modules");
    let example = std::fs::read_link(&modules).unwrap();
    std::fs::remove_file(&modules).unwrap();
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(&example).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != except {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
    (modules, example)
}

/// No page is connected: the task gives no update, and `page_change` is what a page would get, from the observer
/// client.
///
/// The observer holds the modules of the first build only: no app module, because the routes are lazy and the
/// observer asks for none (the ruling of Task 2 for Task 12: no route is compiled at the start). So a change of a
/// route module with no page gives `None`. A module of the first build is a module of a package: here `react`'s
/// `index.js`, which the entry holds, in a copy of the package that the test can change (the refresh runtime is no
/// module of the build since the blocker fix of Task 30). Its change gives `Code`; the same bytes then give `None`,
/// because the observer's patch was reported as run.
#[tokio::test]
async fn with_no_page_the_task_says_what_a_page_would_get() {
    let app = App::new();
    let react = own_package(&app, "react");
    let (dev, first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..DevOptions::default() }).await.unwrap();
    output(&first);
    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_NO_PAGE"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::None));

    let runtime = react.join("index.js");
    // Code, not a comment: a module whose output does not change gives no patch.
    let changed = format!("{}\nglobalThis.ENGINE_NO_PAGE = 1;\n", std::fs::read_to_string(&runtime).unwrap());
    std::fs::write(&runtime, &changed).unwrap();
    let task = dev.change(&[update(runtime.clone())]).await;
    output(&task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::Code));
    let first = dev.observer_patch_modules();
    assert!(first > 1, "the first patch carries the importers of the module too: {first}");
    std::fs::write(&runtime, &changed).unwrap();
    let task = dev.change(&[update(runtime.clone())]).await;
    output(&task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::None));
    // The observer's patch was reported as run: the next one carries the changed module only (as U5 for a page).
    std::fs::write(&runtime, changed.replace("ENGINE_NO_PAGE = 1", "ENGINE_NO_PAGE = 2")).unwrap();
    let task = dev.change(&[update(runtime)]).await;
    assert_eq!(task.page_change, PageChange::Code);
    assert_eq!(dev.observer_patch_modules(), 1);
    dev.close().await.unwrap();
}

/// The page's own updates give `page_change` too: a page that holds the home page gets a patch for its change, and
/// the observer, which holds no route, gets `Noop` for it (the ruling of Task 2 for Task 12).
#[tokio::test]
async fn a_patch_of_a_page_is_the_page_change() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_PAGE"));
    let task = dev.change(&[update(index.clone())]).await;
    output(&task);
    dev.delivered(&patch_of(&task, "c1").file.clone()).await;
    assert_eq!(task.page_change, PageChange::Code);
    let task = dev.change(&[update(index)]).await;
    assert_eq!(task.updates, vec![ClientUpdate::Noop { client: "c1".into() }]);
    assert_eq!(task.page_change, PageChange::None);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn the_observer_is_not_a_page() {
    let app = App::new();
    let react = own_package(&app, "react");
    let (dev, first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..DevOptions::default() }).await.unwrap();
    output(&first);
    dev.register_client(OBSERVER).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_OBSERVER"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert!(!task.updates.iter().any(|update| client_of(update) == OBSERVER), "{:#?}", task.updates);
    assert_eq!(task.updates.len(), 1, "{:#?}", task.updates);
    assert!(matches!(dev.lazy(&app.id_of("app/index.tsx"), OBSERVER).await, Err(LazyError::Unknown)));
    // A page cannot remove the observer either: with no page, what a page would get still comes from it (a module of
    // the first build, as in `with_no_page_the_task_says_what_a_page_would_get`).
    dev.remove_client(OBSERVER).await;
    dev.remove_client("c1").await;
    let runtime = react.join("index.js");
    std::fs::write(&runtime, format!("{}\nglobalThis.ENGINE_OBSERVER = 1;\n", std::fs::read_to_string(&runtime).unwrap())).unwrap();
    let task = dev.change(&[update(runtime)]).await;
    output(&task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::Code));
    dev.close().await.unwrap();
}

fn client_of(update: &ClientUpdate) -> &str {
    match update {
        ClientUpdate::Patch { client, .. } | ClientUpdate::FullReload { client, .. } | ClientUpdate::Noop { client } => client,
    }
}

/// The last two lines of `code`.
fn last_two_lines(code: &str) -> (String, String) {
    let lines: Vec<&str> = code.trim_end_matches('\n').lines().collect();
    let [.., before, last] = lines.as_slice() else { panic!("fewer than two lines: {code}") };
    ((*before).to_string(), (*last).to_string())
}

/// Fact R10: the server adds the delivery statement to each patch and lazy chunk, before the comment of the map, so
/// that the page reports each one that ran.
#[tokio::test]
async fn a_patch_ends_with_the_delivery_statement_before_the_map_comment() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    let lazy = visit(&dev, &app, "app/index.tsx", "c1").await;
    let (statement, comment) = last_two_lines(&lazy.code);
    assert_eq!(statement, format!("__rolldown_runtime__.payloadDelivered(\"{}\");", lazy.file));
    assert!(comment.starts_with("//# sourceMappingURL="), "{comment}");

    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_DELIVERY"));
    let task = dev.change(&[update(index)]).await;
    let patch = patch_of(&task, "c1");
    let (statement, comment) = last_two_lines(&patch.code);
    assert_eq!(statement, format!("__rolldown_runtime__.payloadDelivered(\"{}\");", patch.file));
    assert!(comment.starts_with("//# sourceMappingURL="), "{comment}");
    dev.close().await.unwrap();
}

#[tokio::test]
async fn a_removed_client_gets_no_update() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    dev.register_client("c2").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    visit(&dev, &app, "app/index.tsx", "c2").await;
    dev.remove_client("c2").await;
    // A name that the engine did not make does nothing.
    dev.delivered("../x").await;
    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_REMOVED"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert!(patch_of(&task, "c1").code.contains("ENGINE_REMOVED"));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn an_asset_that_a_changed_module_imports_is_in_the_task() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let png = app.write("app/new.png", [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let index =
        app.write("app/index.tsx", format!("import logo from './new.png'\n{}export const logoUrl = logo\n", app.read("app/index.tsx")));
    let task = dev.change(&[change(png, ChangeKind::Create), update(index)]).await;
    let names: Vec<&String> = output(&task).files.keys().collect();
    assert!(names.iter().any(|name| name.starts_with("assets/new-")), "{names:?}");
    dev.close().await.unwrap();
}

/// Fact U8 (the corrections after Task 8): the memory sink keeps only the assets of the modules of the current graph,
/// so an asset whose import was removed is not in the output of the next task, and the sink does not grow.
#[tokio::test]
async fn an_asset_whose_import_was_removed_is_not_in_the_output() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let home = app.read("app/index.tsx");
    let png = app.write("app/old.png", [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1]);
    let index = app.write("app/index.tsx", format!("import logo from './old.png'\n{home}export const logoUrl = logo\n"));
    let task = dev.change(&[change(png, ChangeKind::Create), update(index.clone())]).await;
    assert!(output(&task).files.keys().any(|name| name.starts_with("assets/old-")));
    let sink = dev.sink_size();
    app.write("app/index.tsx", &home);
    let task = dev.change(&[update(index)]).await;
    let names: Vec<&String> = output(&task).files.keys().collect();
    assert!(!names.iter().any(|name| name.starts_with("assets/old-")), "{names:?}");
    assert_eq!(dev.sink_size().0, sink.0 - 1);
    dev.close().await.unwrap();
}

/// `lib/shared.tsx` is the module of the fixture that a route imports (`app/notes/index.tsx`).
#[tokio::test]
async fn a_module_deleted_under_an_importer_fails_and_its_restore_builds() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let shared = app.root.join("lib/shared.tsx");
    let text = std::fs::read_to_string(&shared).unwrap();
    std::fs::remove_file(&shared).unwrap();
    let task = dev.change(&[change(shared.clone(), ChangeKind::Delete)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import" && d.file.as_deref() == Some("app/notes/index.tsx")), "{found:#?}");
    app.write("lib/shared.tsx", &text);
    let task = dev.change(&[change(shared, ChangeKind::Create)]).await;
    output(&task);
    // The page shows the error; the restore reaches it as a patch (spec 10, the exception after a failed batch).
    assert!(patch_of(&task, "c1").code.contains("MARKER_SHARED_COMPONENT"), "{:#?}", task.updates);
    assert_eq!(task.page_change, PageChange::Code);
    dev.close().await.unwrap();
}

// Task 12 fixes (review of Task 12, probes p1 to p9).

/// Whether `task` gives `client` a patch that holds `marker`.
fn has_patch(task: &Task, client: &str, marker: &str) -> bool {
    task.updates.iter().any(|u| matches!(u, ClientUpdate::Patch { client: c, patch } if c == client && patch.code.contains(marker)))
}

/// Whether `task` gives `client` a reload.
fn has_reload(task: &Task, client: &str) -> bool {
    task.updates.iter().any(|u| matches!(u, ClientUpdate::FullReload { client: c, .. } if c == client))
}

/// p1: a module deleted under its importer (an error), then written again with new bytes: the page gets the new code.
#[tokio::test]
async fn a_deleted_module_written_again_with_new_bytes_reaches_the_page() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let shared = app.root.join("lib/shared.tsx");
    let text = std::fs::read_to_string(&shared).unwrap();
    std::fs::remove_file(&shared).unwrap();
    errors(&dev.change(&[change(shared.clone(), ChangeKind::Delete)]).await);
    app.write("lib/shared.tsx", text.replace("MARKER_SHARED_COMPONENT", "P1_NEW"));
    let task = dev.change(&[change(shared, ChangeKind::Create)]).await;
    output(&task);
    assert!(has_patch(&task, "c1", "P1_NEW") || has_reload(&task, "c1"), "{:#?}", task.updates);
    assert_ne!(task.page_change, PageChange::None);
    dev.close().await.unwrap();
}

/// p2: a module deleted under its importer, then the importer no longer imports it: the fix reaches the page.
#[tokio::test]
async fn the_fix_of_the_importer_of_a_deleted_module_reaches_the_page() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let shared = app.root.join("lib/shared.tsx");
    std::fs::remove_file(&shared).unwrap();
    errors(&dev.change(&[change(shared, ChangeKind::Delete)]).await);
    let notes = app.write(
        "app/notes/index.tsx",
        "import { Text, View } from 'react-native'\nexport default function NotesPage() {\n    return <View><Text>P2_FIX</Text></View>\n}\n",
    );
    let task = dev.change(&[update(notes)]).await;
    output(&task);
    assert!(has_patch(&task, "c1", "P2_FIX") || has_reload(&task, "c1"), "{:#?}", task.updates);
    assert_ne!(task.page_change, PageChange::None);
    dev.close().await.unwrap();
}

/// p3: a rename in one batch (a create, a delete, and the importer changed to the new name).
#[tokio::test]
async fn a_rename_with_its_importer_in_one_batch_patches_the_page() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let shared = app.root.join("lib/shared.tsx");
    let text = std::fs::read_to_string(&shared).unwrap();
    let other = app.write("lib/other.tsx", text.replace("MARKER_SHARED_COMPONENT", "P3_RENAMED"));
    std::fs::remove_file(&shared).unwrap();
    let notes = app.write("app/notes/index.tsx", app.read("app/notes/index.tsx").replace("lib/shared'", "lib/other'"));
    let task = dev.change(&[change(other.clone(), ChangeKind::Create), change(shared, ChangeKind::Delete), update(notes)]).await;
    output(&task);
    assert!(has_patch(&task, "c1", "P3_RENAMED"), "{:#?}", task.updates);
    dev.delivered(&patch_of(&task, "c1").file.clone()).await;
    app.write("lib/other.tsx", text.replace("MARKER_SHARED_COMPONENT", "P3_NEXT"));
    let task = dev.change(&[update(other)]).await;
    assert!(has_patch(&task, "c1", "P3_NEXT"), "{:#?}", task.updates);
    dev.close().await.unwrap();
}

/// p4: a delete (an error) and an edit of another held module in one batch, then the restore: the edit reaches the
/// page.
#[tokio::test]
async fn an_edit_in_the_batch_of_a_failed_delete_reaches_the_page_after_the_restore() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let shared = app.root.join("lib/shared.tsx");
    let text = std::fs::read_to_string(&shared).unwrap();
    std::fs::remove_file(&shared).unwrap();
    let index = app.write("app/index.tsx", home_page(&app, "P4_EDIT"));
    errors(&dev.change(&[change(shared.clone(), ChangeKind::Delete), update(index)]).await);
    app.write("lib/shared.tsx", &text);
    let task = dev.change(&[change(shared, ChangeKind::Create)]).await;
    output(&task);
    assert!(has_patch(&task, "c1", "P4_EDIT") || has_reload(&task, "c1"), "{:#?}", task.updates);
    dev.close().await.unwrap();
}

/// p5: a delete whose importer stops importing it in the same batch builds; the module written again and imported
/// again reaches the page.
#[tokio::test]
async fn a_module_deleted_and_no_longer_imported_then_back_reaches_the_page() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let shared = app.root.join("lib/shared.tsx");
    let text = std::fs::read_to_string(&shared).unwrap();
    let original = app.read("app/notes/index.tsx");
    std::fs::remove_file(&shared).unwrap();
    let notes = app.write(
        "app/notes/index.tsx",
        "import { Text, View } from 'react-native'\nexport default function NotesPage() {\n    return <View><Text>P5_NO_SHARED</Text></View>\n}\n",
    );
    let task = dev.change(&[change(shared.clone(), ChangeKind::Delete), update(notes.clone())]).await;
    output(&task);
    assert!(has_patch(&task, "c1", "P5_NO_SHARED"), "{:#?}", task.updates);
    dev.delivered(&patch_of(&task, "c1").file.clone()).await;
    app.write("lib/shared.tsx", text.replace("MARKER_SHARED_COMPONENT", "P5_BACK"));
    app.write("app/notes/index.tsx", &original);
    let task = dev.change(&[change(shared, ChangeKind::Create), update(notes)]).await;
    assert!(has_patch(&task, "c1", "P5_BACK"), "{:#?}", task.updates);
    dev.close().await.unwrap();
}

/// p6: the delivery statement has no mapping, and the line of the changed text still maps.
#[tokio::test]
async fn the_delivery_statement_leaves_the_map_of_the_code() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    let lazy = visit(&dev, &app, "app/index.tsx", "c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "P6_MARK"));
    let task = dev.change(&[update(index)]).await;
    let patch = patch_of(&task, "c1").clone();
    for (code, map) in [(lazy.code, lazy.map), (patch.code, patch.map)] {
        let map: serde_json::Value = serde_json::from_str(&map.expect("a map")).unwrap();
        let mapped: Vec<usize> =
            map["mappings"].as_str().unwrap().split(';').enumerate().filter(|(_, line)| !line.is_empty()).map(|(i, _)| i).collect();
        let lines: Vec<&str> = code.lines().collect();
        let statement = lines.iter().position(|l| l.starts_with("__rolldown_runtime__.payloadDelivered")).unwrap();
        let marker = lines.iter().position(|l| l.contains("P6_MARK") || l.contains("MARKER_HOME_PAGE")).unwrap();
        assert!(mapped.iter().all(|line| *line < statement), "{mapped:?} {statement}");
        assert!(mapped.contains(&marker));
    }
    dev.close().await.unwrap();
}

/// p7: each edit of an imported image gives a new name; the sink keeps only the current one.
#[tokio::test]
async fn an_edited_image_leaves_one_file_in_the_sink() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let home = app.read("app/index.tsx");
    let png = app.write("app/img.png", [0x89, b'P', b'N', b'G', 0]);
    let index = app.write("app/index.tsx", format!("import logo from './img.png'\n{home}export const logoUrl = logo\n"));
    output(&dev.change(&[change(png.clone(), ChangeKind::Create), update(index)]).await);
    let base = dev.sink_size().0;
    for n in 1..=5u8 {
        app.write("app/img.png", [0x89, b'P', b'N', b'G', n]);
        let task = dev.change(&[update(png.clone())]).await;
        let names: Vec<&String> = output(&task).files.keys().filter(|k| k.starts_with("assets/img-")).collect();
        assert_eq!(names.len(), 1, "edit {n}: {names:?}");
    }
    assert_eq!(dev.sink_size().0, base);
    dev.close().await.unwrap();
}

/// p8: an asset that only a dynamic `import()` reaches. In dev mode each dynamic import is a lazy proxy (fact R13), so
/// the page asks for it as for a route: `lazy` gives it (the engine made the proxy), its output has the asset, and the
/// asset stays in the output of later tasks while the page uses it.
#[tokio::test]
async fn an_asset_of_a_dynamic_import_stays() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let home = app.read("app/index.tsx");
    let png = app.write("app/dyn.png", [0x89, b'P', b'N', b'G', 7]);
    let index = app.write("app/index.tsx", format!("{home}export const later = () => import('./dyn.png')\n"));
    let task = dev.change(&[change(png, ChangeKind::Create), update(index.clone())]).await;
    output(&task);
    dev.delivered(&patch_of(&task, "c1").file.clone()).await;
    let chunk = visit(&dev, &app, "app/dyn.png", "c1").await;
    assert!(chunk.output.files.keys().any(|k| k.starts_with("assets/dyn-")), "{:?}", chunk.output.files.keys().collect::<Vec<_>>());
    app.write("app/index.tsx", format!("{home}export const later = () => import('./dyn.png')\nexport const other = 1\n"));
    let task = dev.change(&[update(index)]).await;
    let names: Vec<&String> = output(&task).files.keys().filter(|k| k.starts_with("assets/dyn-")).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    dev.close().await.unwrap();
}

/// Each dynamic import of app code is a lazy proxy of the engine, which `lazy` gives as it gives a route; an id that
/// no dynamic import made stays unknown.
#[tokio::test]
async fn a_dynamic_import_of_app_code_is_a_lazy_chunk() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    app.write("lib/later.ts", "export const later = 'ENGINE_LATER'\n");
    assert!(matches!(dev.lazy(&app.id_of("lib/later.ts"), "c1").await, Err(LazyError::Unknown)));
    let index = app.write("app/index.tsx", format!("{}export const load = () => import('../lib/later')\n", app.read("app/index.tsx")));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    let chunk = visit(&dev, &app, "lib/later.ts", "c1").await;
    assert!(chunk.code.contains("ENGINE_LATER"), "{}", chunk.code);
    dev.close().await.unwrap();
}

/// Review item 4: an import of an asset with a query is the module of that id; its file stays.
#[tokio::test]
async fn an_asset_imported_with_a_query_stays() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let home = app.read("app/index.tsx");
    let png = app.write("app/q.png", [0x89, b'P', b'N', b'G', 9]);
    let index = app.write("app/index.tsx", format!("import q from './q.png?x'\n{home}export const qUrl = q\n"));
    let task = dev.change(&[change(png, ChangeKind::Create), update(index)]).await;
    let names: Vec<&String> = output(&task).files.keys().filter(|k| k.starts_with("assets/q-")).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    dev.close().await.unwrap();
}

/// p9: a full build with a page connected: the page loads again.
#[tokio::test]
async fn a_full_build_reloads_each_page() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let task = dev.full_build().await.unwrap();
    output(&task);
    assert_eq!(task.updates, vec![ClientUpdate::FullReload { client: "c1".into(), reason: "full build".into() }]);
    assert_eq!(task.page_change, PageChange::Reload("full build".into()));
    dev.close().await.unwrap();
}

/// A full build that fails leaves the engine to give the next change as a full build with no updates: that build,
/// when it builds, reloads each page.
#[tokio::test]
async fn a_good_change_after_a_failed_full_build_reloads_each_page() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let index = app.root.join("app/index.tsx");
    let good = home_page(&app, "ENGINE_AFTER_FAILED_FULL_BUILD");
    app.write("app/index.tsx", "export default function (");
    errors(&dev.full_build().await.unwrap());
    app.write("app/index.tsx", &good);
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert!(has_patch(&task, "c1", "ENGINE_AFTER_FAILED_FULL_BUILD") || has_reload(&task, "c1"), "{:#?}", task.updates);
    assert_ne!(task.page_change, PageChange::None);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn a_new_route_file_is_in_the_entry_after_a_full_build() {
    let app = App::new();
    let dev = start(&app).await;
    app.write(
        "app/extra.tsx",
        "import { Text } from 'react-native'\n\nexport default function Extra() {\n    return <Text>ENGINE_EXTRA</Text>\n}\n",
    );
    let task = dev.full_build().await.unwrap();
    assert!(text(output(&task), "assets/entry.js").contains("\"/app/extra.tsx\""));
    assert!(dev.lazy_ids().contains(&app.id_of("app/extra.tsx")));
    // No page: a page would load the new entry again.
    assert_eq!(task.updates, Vec::new());
    assert_eq!(task.page_change, PageChange::Reload("full build".into()));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn a_deleted_route_file_is_gone_after_a_full_build() {
    let app = App::new();
    let dev = start(&app).await;
    std::fs::remove_file(app.root.join("app/(info)/about.tsx")).unwrap();
    let task = dev.full_build().await.unwrap();
    assert!(!text(output(&task), "assets/entry.js").contains("\"/app/(info)/about.tsx\""));
    assert!(!dev.lazy_ids().contains(&app.id_of("app/(info)/about.tsx")));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn two_changes_in_one_call_are_one_task() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let notes = app.write("app/notes/index.tsx", app.read("app/notes/index.tsx").replace("MARKER_NOTES_INDEX", "ENGINE_TWO_A"));
    let shared = app.write("lib/shared.tsx", app.read("lib/shared.tsx").replace("MARKER_SHARED_COMPONENT", "ENGINE_TWO_B"));
    let task = dev.change(&[update(notes), update(shared)]).await;
    output(&task);
    assert_eq!(task.transformed, vec!["app/notes/index.tsx".to_string(), "lib/shared.tsx".to_string()]);
    let patch = patch_of(&task, "c1");
    assert!(patch.code.contains("ENGINE_TWO_A") && patch.code.contains("ENGINE_TWO_B"), "{}", patch.code);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn fast_refresh_is_the_option_of_the_start() {
    let app = App::new();
    let dev = start(&app).await;
    assert!(!dev.fast_refresh());
    dev.close().await.unwrap();
    let (dev, _) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..DevOptions::default() }).await.unwrap();
    assert!(dev.fast_refresh());
    dev.close().await.unwrap();
}

/// Required by the review of Task 14 (D31): the ids that a page sees are relative to the app. No file of the output,
/// no lazy chunk, no patch and no lazy id holds the app's absolute path; `lazy` takes the relative id (a route and a
/// dynamic import of app code) and refuses an absolute id or one that leaves the app.
#[tokio::test]
async fn no_page_file_chunk_patch_or_lazy_id_holds_the_app_path() {
    let app = App::new();
    let root = app.root.display().to_string();
    let (dev, first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..DevOptions::default() }).await.unwrap();
    let held_by_page = |name: &str, bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        if let Some(at) = text.find(&root) {
            panic!("{name} holds the app path {root}:\n{}", &text[at.saturating_sub(200)..(at + 300).min(text.len())]);
        }
    };
    for (name, bytes) in &output(&first).files {
        held_by_page(name, bytes);
    }
    let ids = dev.lazy_ids();
    assert!(ids.contains(&"app/index.tsx?rolldown-lazy=1".to_string()), "{ids:?}");
    assert!(text(output(&first), "assets/entry.js").contains("\"app/index.tsx?rolldown-lazy=1\""));
    dev.register_client("c1").await;
    let chunk = visit(&dev, &app, "app/index.tsx", "c1").await;
    held_by_page(&chunk.file, chunk.code.as_bytes());
    held_by_page("the map of the lazy chunk", chunk.map.as_deref().unwrap_or("").as_bytes());
    for (name, bytes) in &chunk.output.files {
        held_by_page(name, bytes);
    }
    // A dynamic import of app code: its proxy id in the patch is relative too, and `lazy` takes it.
    app.write("lib/later.ts", "export const later = 'ENGINE_LATER'\n");
    let index = app.write("app/index.tsx", format!("{}export const load = () => import('../lib/later')\n", app.read("app/index.tsx")));
    let task = dev.change(&[update(index)]).await;
    for (name, bytes) in &output(&task).files {
        held_by_page(name, bytes);
    }
    let patch = patch_of(&task, "c1");
    held_by_page(&patch.file, patch.code.as_bytes());
    held_by_page("the map of the patch", patch.map.as_deref().unwrap_or("").as_bytes());
    assert!(patch.code.contains("\"lib/later.ts?rolldown-lazy=1\""), "{}", patch.code);
    dev.delivered(&patch.file).await;
    let later = visit(&dev, &app, "lib/later.ts", "c1").await;
    assert!(later.code.contains("ENGINE_LATER"), "{}", later.code);
    held_by_page(&later.file, later.code.as_bytes());
    for id in [
        format!("{root}/app/index.tsx?rolldown-lazy=1"),
        "../app/index.tsx?rolldown-lazy=1".into(),
        "app/../app/index.tsx?rolldown-lazy=1".into(),
    ] {
        assert!(matches!(dev.lazy(&id, "c1").await, Err(LazyError::Unknown)), "{id}");
    }
    dev.close().await.unwrap();
}

/// The review of Task 22 (item 1): a source map counts the columns of a line in UTF-16 units, so the padding of a lazy
/// id is by those units, not by bytes. Under an app path with letters that are not ASCII, each mapping after the lazy
/// id on its line still points at the same text in the source.
#[tokio::test]
async fn a_padded_lazy_id_keeps_the_columns_of_the_map_under_a_path_that_is_not_ascii() {
    let app = App::with_prefix("dév-ü-");
    assert!(!app.root.to_string_lossy().is_ascii());
    let dev = start(&app).await;
    dev.register_client("c1").await;
    app.write("lib/later.ts", "export const laterValue = 1\n");
    let source = format!(
        "{}export const load = () => import('../lib/later').then((m) => m.laterValue + String(m.laterValue))\n",
        app.read("app/index.tsx")
    );
    app.write("app/index.tsx", &source);
    let chunk = visit(&dev, &app, "app/index.tsx", "c1").await;
    let (line, text) = chunk.code.lines().enumerate().find(|(_, text)| text.contains("requestLazy(")).expect("a line with the lazy id");
    let end = text.find("?rolldown-lazy=1").expect("the lazy id") + "?rolldown-lazy=1".len();
    let after = u32::try_from(text[..end].encode_utf16().count()).unwrap();
    let units: Vec<u16> = text.encode_utf16().collect();
    let (source_line, source_text) = source.lines().enumerate().find(|(_, text)| text.contains("import('../lib/later')")).unwrap();
    let source_units: Vec<u16> = source_text.encode_utf16().collect();
    let map = oxc_sourcemap::SourceMap::from_json_string(chunk.map.as_deref().expect("a map")).unwrap();
    let line = u32::try_from(line).unwrap();
    let mut checked = 0;
    for token in map.get_tokens().filter(|token| token.get_dst_line() == line && token.get_dst_col() > after) {
        if token.get_src_line() != u32::try_from(source_line).unwrap() {
            continue;
        }
        let generated = units.get(token.get_dst_col() as usize).copied();
        let written = source_units.get(token.get_src_col() as usize).copied();
        assert_eq!(
            generated.map(|unit| char::from_u32(u32::from(unit))),
            written.map(|unit| char::from_u32(u32::from(unit))),
            "the mapping at column {} of `{text}` points at column {} of `{source_text}`",
            token.get_dst_col(),
            token.get_src_col()
        );
        checked += 1;
    }
    assert!(checked > 0, "no mapping after the lazy id on `{text}`");
    dev.close().await.unwrap();
}

/// Makes `node_modules` of `app` a directory of links to each entry of the example's, and a link `name` to `target`:
/// a workspace package that is linked from a place outside the app (as TinyCld's packages are).
fn link_package(app: &App, name: &str, target: &Path) {
    let modules = app.root.join("node_modules");
    let example = std::fs::read_link(&modules).unwrap();
    std::fs::remove_file(&modules).unwrap();
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(&example).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    std::os::unix::fs::symlink(target, modules.join(name)).unwrap();
}

/// Each string literal of `code` that ends with the lazy query or starts with `@ext/` (a lazy id as a page sees it).
fn lazy_literals(code: &str) -> Vec<String> {
    code.split('"')
        .skip(1)
        .step_by(2)
        .filter(|text| text.ends_with("?rolldown-lazy=1") || text.starts_with("@ext/"))
        .map(String::from)
        .collect()
}

/// The ruling after Task 22 (D31): a lazy id of a file outside the app (a dynamic import of a linked workspace
/// package) reaches a page as an opaque token of the session (`@ext/<n>`), padded with spaces to the length of the
/// engine's id so that no column moves; `lazy` maps the token back. No page file, patch, chunk or map holds the
/// package's absolute path, and `lazy` refuses that path and a token that it did not give.
#[tokio::test]
async fn a_lazy_id_outside_the_app_is_an_opaque_token() {
    let app = App::new();
    let outside = ferrobase_testlog::private_tempdir();
    let package = outside.path().canonicalize().unwrap().join("linkedpkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("package.json"), "{ \"name\": \"linkedpkg\", \"version\": \"1.0.0\" }\n").unwrap();
    std::fs::write(package.join("later.js"), "export const later = 'ENGINE_LINKED_LATER'\n").unwrap();
    link_package(&app, "linkedpkg", &package);
    let outside_root = package.parent().unwrap().display().to_string();
    let root = app.root.display().to_string();
    let held_by_page = |name: &str, bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        for path in [&outside_root, &root] {
            if let Some(at) = text.find(path.as_str()) {
                panic!("{name} holds the path {path}:\n{}", &text[at.saturating_sub(200)..(at + 300).min(text.len())]);
            }
        }
    };
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let index =
        app.write("app/index.tsx", format!("{}export const load = () => import('linkedpkg/later.js')\n", app.read("app/index.tsx")));
    let task = dev.change(&[update(index)]).await;
    for (name, bytes) in &output(&task).files {
        held_by_page(name, bytes);
    }
    let patch = patch_of(&task, "c1");
    held_by_page(&patch.file, patch.code.as_bytes());
    held_by_page("the map of the patch", patch.map.as_deref().unwrap_or("").as_bytes());
    let tokens: Vec<String> = lazy_literals(&patch.code).into_iter().filter(|id| id.starts_with("@ext/")).collect();
    let [id] = tokens.as_slice() else { panic!("one token in the patch: {tokens:?}\n{}", patch.code) };
    let engine_id = format!("{}/later.js?rolldown-lazy=1", package.display());
    let padded = format!("\"{id}\"{}", " ".repeat(engine_id.len() - id.len()));
    assert!(patch.code.contains(&padded), "the token is padded to the length of the engine's id: {padded:?}\n{}", patch.code);
    dev.delivered(&patch.file).await;
    let chunk = match dev.lazy(id.as_str(), "c1").await {
        Ok(chunk) => chunk,
        Err(error) => panic!("the lazy compile of {id} failed: {error:#?}"),
    };
    assert!(chunk.code.contains("ENGINE_LINKED_LATER"), "{}", chunk.code);
    held_by_page(&chunk.file, chunk.code.as_bytes());
    held_by_page("the map of the lazy chunk", chunk.map.as_deref().unwrap_or("").as_bytes());
    for (name, bytes) in &chunk.output.files {
        held_by_page(name, bytes);
    }
    for refused in [engine_id.as_str(), "@ext/999", "@ext/", "@ext/0/../x"] {
        assert!(matches!(dev.lazy(refused, "c1").await, Err(LazyError::Unknown)), "{refused}");
    }
    dev.close().await.unwrap();
}

/// The review of Task 22 (HIGH): a package of a workspace, linked into `node_modules` from a place outside the app,
/// does `import('./later.js')` itself. The page gets a token for it, and the token loads the module.
#[tokio::test]
async fn a_dynamic_import_inside_a_linked_package_loads_by_its_token() {
    let app = App::new();
    let outside = ferrobase_testlog::private_tempdir();
    let package = outside.path().canonicalize().unwrap().join("linkedpkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("package.json"), "{ \"name\": \"linkedpkg\", \"version\": \"1.0.0\", \"main\": \"index.js\" }\n").unwrap();
    std::fs::write(package.join("index.js"), "export const load = () => import('./later.js')\n").unwrap();
    std::fs::write(package.join("later.js"), "export const later = 'ENGINE_LINKED_INSIDE'\n").unwrap();
    link_package(&app, "linkedpkg", &package);
    let outside_root = package.parent().unwrap().display().to_string();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let index = app.write(
        "app/index.tsx",
        format!("import {{ load }} from 'linkedpkg'\n{}export const loadLater = load\n", app.read("app/index.tsx")),
    );
    let task = dev.change(&[update(index)]).await;
    output(&task);
    let patch = patch_of(&task, "c1");
    assert!(!patch.code.contains(&outside_root), "the patch holds the package's path:\n{}", patch.code);
    let tokens: Vec<String> = lazy_literals(&patch.code).into_iter().filter(|id| id.starts_with("@ext/")).collect();
    let [id] = tokens.as_slice() else { panic!("one token in the patch: {tokens:?}\n{}", patch.code) };
    dev.delivered(&patch.file).await;
    let chunk = match dev.lazy(id, "c1").await {
        Ok(chunk) => chunk,
        Err(error) => panic!("the lazy compile of {id} failed: {error:#?}"),
    };
    assert!(chunk.code.contains("ENGINE_LINKED_INSIDE"), "{}", chunk.code);
    assert!(!chunk.code.contains(&outside_root), "the chunk holds the package's path:\n{}", chunk.code);
    dev.close().await.unwrap();
}

/// Final review, item 1: a reload is a new page, and the page before it is gone. 200 loads of the home page with no
/// edit, each page removed before the next one comes, give one chunk name and one compile, and the engine keeps one
/// chunk.
#[tokio::test]
async fn two_hundred_loads_of_a_route_with_no_edit_compile_it_once() {
    let app = App::new();
    let dev = start(&app).await;
    let mut names = std::collections::BTreeSet::new();
    for load in 0..200 {
        let client = format!("load-{load}");
        dev.register_client(&client).await;
        let chunk = dev.lazy(&app.id_of("app/index.tsx"), &client).await.unwrap();
        dev.delivered_by(&client, &chunk.file).await;
        assert_eq!(dev.remove_client(&client).await, vec![chunk.file.clone()], "load {load}");
        names.insert(chunk.file);
    }
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(dev.lazy_compiles(), 1);
    assert_eq!(dev.kept().lazy_chunks, 1);
    dev.close().await.unwrap();
}

/// The patch of `task` for the client `client`.
fn patch_for<'a>(task: &'a Task, client: &str) -> &'a Patch {
    task.updates
        .iter()
        .find_map(|update| match update {
            ClientUpdate::Patch { client: to, patch } if to == client => Some(patch),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no patch for {client}: {:#?}", task.updates))
}

/// Final review, item 1: a lazy chunk is shared by route and content. A second page whose record is that of the first
/// page at its compile gets the first page's chunk, with its name, and no compile runs. When the second page runs it,
/// the engine records the chunk's modules for that page, so an edit of the route is a patch with the route for it. A
/// page after the edit gets a chunk of its own. The chunk is released when no page holds it.
#[tokio::test]
async fn a_second_page_of_a_route_gets_the_same_chunk_with_no_compile() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    let first = visit(&dev, &app, "app/index.tsx", "c1").await;
    let compiles = dev.lazy_compiles();
    dev.register_client("c2").await;
    let second = dev.lazy(&app.id_of("app/index.tsx"), "c2").await.unwrap();
    assert_eq!((second.file.as_str(), second.code.as_str()), (first.file.as_str(), first.code.as_str()));
    assert_eq!(dev.lazy_compiles(), compiles, "the second page's chunk was compiled again");
    dev.delivered_by("c2", &second.file).await;
    assert_eq!(dev.kept().lazy_chunks, 1);
    // The engine recorded the chunk's modules for c2 as for c1: the next route of c1 is the next route of c2 too.
    let notes = visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let compiles = dev.lazy_compiles();
    let notes_of_c2 = dev.lazy(&app.id_of("app/notes/index.tsx"), "c2").await.unwrap();
    assert_eq!(notes_of_c2.file, notes.file, "the record of c2 is not the record of c1");
    assert_eq!(dev.lazy_compiles(), compiles);
    dev.delivered_by("c2", &notes.file).await;
    assert_eq!(dev.kept().lazy_chunks, 2);

    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_SHARED_EDIT"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    for client in ["c1", "c2"] {
        let patch = patch_for(&task, client);
        assert!(patch.code.contains("ENGINE_SHARED_EDIT"), "the patch of {client}: {}", patch.code);
    }
    // The engine records what c2 ran: its patch carries no module of the chunk again, as the patch of c1.
    let factories = |client: &str| patch_for(&task, client).code.matches("registerFactory(").count();
    assert_eq!(factories("c2"), factories("c1"), "the patch of c2 carries modules that it ran with the shared chunk");
    dev.register_client("c3").await;
    let third = dev.lazy(&app.id_of("app/index.tsx"), "c3").await.unwrap();
    assert_ne!(third.file, first.file, "a page after an edit got the chunk of the old source");
    assert!(third.code.contains("ENGINE_SHARED_EDIT"), "{}", third.code);
    assert_eq!(dev.kept().lazy_chunks, 3);

    assert!(dev.remove_client("c1").await.is_empty(), "c2 still holds the first chunks");
    let mut released = vec![first.file.clone(), notes.file.clone()];
    released.sort();
    assert_eq!(dev.remove_client("c2").await, released);
    assert_eq!(dev.remove_client("c3").await, vec![third.file.clone()]);
    assert_eq!(dev.kept().lazy_chunks, 0);
    dev.close().await.unwrap();
}

/// A client package `name` of `root` that requires `peers`, with its routes in `routes`.
fn client_package(root: &Path, name: &str, peers: &[&str]) -> ferrobase_build::ClientPackage {
    ferrobase_build::ClientPackage {
        name: name.into(),
        version: "1.0.0".into(),
        dir: root.join("packages").join(name),
        companion: None,
        companion_missing: None,
        routes: Some("routes".into()),
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
        schema: None,
        required_peers: peers.iter().map(|peer| (*peer).to_string()).collect(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: std::collections::BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: std::collections::BTreeMap::new(),
        config_bools: Vec::new(),
    }
}

/// G25 in dev: `kit` (`@t/kit`, exports `./ui/*`; the fixture's shell has routes at `/notes`) is a link from
/// `root/packages/kit` to a directory outside the app, and the route of `extra` imports `@t/kit/ui/card` by its npm
/// name. Returns the watch of that set and the real path of `ui/card.tsx`.
fn linked_peer(root: &Path, outside: &Path) -> (ferrobase_build::CompileWatch, PathBuf) {
    let packages = root.join("packages");
    std::fs::create_dir_all(&packages).unwrap();
    let kit = outside.join("kit");
    std::fs::create_dir_all(kit.join("routes")).unwrap();
    std::fs::create_dir_all(kit.join("ui")).unwrap();
    std::fs::write(kit.join("package.json"), "{\"name\": \"@t/kit\"}\n").unwrap();
    std::fs::write(kit.join("routes/index.tsx"), "export default function Index() { return 'MARKER_KIT_INDEX' }\n").unwrap();
    let card = kit.join("ui/card.tsx");
    std::fs::write(&card, "export function Card() { return 'MARKER_V1' }\n").unwrap();
    std::os::unix::fs::symlink(&kit, packages.join("kit")).unwrap();
    std::fs::create_dir_all(packages.join("extra/routes")).unwrap();
    std::fs::write(
        packages.join("extra/routes/index.tsx"),
        "import { Card } from '@t/kit/ui/card'\nexport default function Extra() { return Card() }\n",
    )
    .unwrap();
    let importing = |name: &str, exports: serde_json::Value, peers: &[&str]| ferrobase_build::ImportingPackage {
        name: name.to_string(),
        npm: Some(format!("@t/{name}")),
        dir: packages.join(name).canonicalize().unwrap(),
        schema: None,
        exports: if exports.is_null() {
            ferrobase_build::PackageExports::default()
        } else {
            ferrobase_build::parse_exports(&exports).unwrap()
        },
        required_peers: peers.iter().map(|peer| (*peer).to_string()).collect(),
        optional_peers: Vec::new(),
        peer_sources: std::collections::BTreeMap::new(),
        client_only: Vec::new(),
    };
    let imports = ferrobase_build::PackageImports::new(
        vec![importing("extra", serde_json::Value::Null, &["kit"]), importing("kit", serde_json::json!({"./ui/*": "./ui/*"}), &[])],
        std::collections::BTreeMap::new(),
        Vec::new(),
    )
    .unwrap();
    let watch = ferrobase_build::CompileWatch::default()
        .with_client_packages(vec![client_package(root, "extra", &["kit"]), client_package(root, "kit", &[])])
        .with_package_imports(imports);
    (watch, card.canonicalize().unwrap())
}

/// Spec 14.4.7: an edit of an entry of a peer that the app links from outside reaches the screen of its importer by Fast
/// Refresh: one module, by the id of its real path (no second module through the link), and no reload.
#[tokio::test]
async fn an_edit_of_a_linked_peer_entry_reaches_its_importer_by_fast_refresh() {
    let app = App::new();
    let outside = ferrobase_testlog::private_tempdir();
    let (watch, card) = linked_peer(&app.root, &outside.path().canonicalize().unwrap());
    let (dev, first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, watch, ..DevOptions::default() }).await.unwrap();
    output(&first);
    dev.register_client("c1").await;
    let id = dev.lazy_ids().into_iter().find(|id| id.contains("packages/extra")).expect("the lazy id of the route of extra");
    let chunk = dev.lazy(&id, "c1").await.unwrap_or_else(|error| panic!("{error:#?}"));
    dev.delivered(&chunk.file).await;
    assert!(chunk.code.contains("MARKER_V1"), "{}", chunk.code);
    std::fs::write(&card, "export function Card() { return 'MARKER_V2' }\n").unwrap();
    let task = dev.change(&[update(card.clone())]).await;
    output(&task);
    let patch = patch_of(&task, "c1");
    assert!(patch.code.contains("MARKER_V2"), "{}", patch.code);
    // The change names the real path, and the engine finds the one module of that id: the module id of the entry is its
    // canonical path, not a second one through the link.
    assert_eq!(patch.changed_ids.len(), 1, "{:?}", patch.changed_ids);
    assert_eq!(patch.code.matches("MARKER_V2").count(), 1, "two modules of one file: {}", patch.code);
    dev.close().await.unwrap();
}

/// The twin on native: the edit is a patch of the one module, no reload.
#[tokio::test]
async fn an_edit_of_a_linked_peer_entry_reaches_its_importer_on_native() {
    let app = crate::native_app::App::new();
    let outside = ferrobase_testlog::private_tempdir();
    let (watch, card) = linked_peer(&app.root, &outside.path().canonicalize().unwrap());
    let options =
        ferrobase_build::NativeDevOptions { fast_refresh: true, watch, ..crate::native_app::options(ferrobase_build::Platform::Ios) };
    let (dev, first) = ferrobase_build::DevNative::start(&app.root, options).await.unwrap();
    let bundle = match &first.build {
        Ok(output) => output.chunk.clone(),
        Err(errors) => panic!("{errors:#?}"),
    };
    assert!(bundle.contains("MARKER_V1"), "the first bundle has no entry of the peer");
    dev.register_client("c1").await;
    std::fs::write(&card, "export function Card() { return 'MARKER_V2' }\n").unwrap();
    let task = dev.change(&[update(card.clone())]).await;
    if let Err(errors) = &task.build {
        panic!("{errors:#?}");
    }
    let patch = task
        .updates
        .iter()
        .find_map(|update| match update {
            ClientUpdate::Patch { client, patch } if client == "c1" => Some(patch),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no patch for c1: {:#?}", task.updates));
    assert!(patch.code.contains("MARKER_V2"), "{}", patch.code);
    assert_eq!(patch.changed_ids.len(), 1, "{:?}", patch.changed_ids);
    assert_eq!(patch.code.matches("MARKER_V2").count(), 1, "two modules of one file: {}", patch.code);
    dev.close().await.unwrap();
}

/// Review 16, item 7: the source files of a native platform, which the web build resolves for no import with no suffix.
#[test]
fn the_native_only_files_are_the_source_files_of_a_native_platform() {
    for path in ["lib/platform.native.ts", "a/b.ios.tsx", "c.android.js", "d.native.jsx", "e.ios.mjs"] {
        assert!(DevWeb::native_only(Path::new(path)), "{path}");
    }
    for path in ["lib/platform.ts", "lib/platform.web.ts", "native.ts", "a.native.css", "lib/native/a.ts", "ios.android", "a.native"] {
        assert!(!DevWeb::native_only(Path::new(path)), "{path}");
    }
}

/// The paths of a set of failed imports (`DevWeb::missing`), as a set.
fn missing_paths(missing: &MissingSet) -> BTreeSet<PathBuf> {
    missing.paths.keys().cloned().collect()
}

/// The roots of a set of failed imports, as a set.
fn missing_roots(missing: &MissingSet) -> BTreeSet<PathBuf> {
    missing.roots.keys().cloned().collect()
}

/// Writes `app/notes/index.tsx` with an import of `name` from `specifier` and a use of it; returns its path.
fn notes_importing(app: &App, name: &str, specifier: &str) -> PathBuf {
    let notes = app.read("app/notes/index.tsx");
    app.write("app/notes/index.tsx", format!("import {{ {name} }} from '{specifier}'\n{notes}\nexport const usesFresh = () => {name}\n"))
}

/// Plan nb-g40, Task 3 (R2, R3): a failed relative import of app code records each path that would resolve it, by the
/// resolver's own options; a good build after the new file leaves no record.
#[tokio::test]
async fn a_failed_import_records_the_paths_that_would_resolve_it() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let notes = notes_importing(&app, "freshValue", "../../lib/fresh-value");
    let task = dev.change(&[change(notes.clone(), ChangeKind::Update)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import"), "{found:#?}");
    let missing = dev.missing();
    let lib = app.root.join("lib");
    let paths = missing_paths(&missing);
    for name in ["fresh-value.ts", "fresh-value.tsx", "fresh-value/index.ts", "fresh-value/package.json"] {
        assert!(paths.contains(&lib.join(name)), "{name}: {paths:#?}");
    }
    assert!(!paths.contains(&lib.join("shared.tsx")), "{paths:#?}");
    let importers = BTreeSet::from([notes.display().to_string()]);
    assert_eq!(missing.paths.get(&lib.join("fresh-value.ts")), Some(&importers));
    assert_eq!(missing_roots(&missing), BTreeSet::new());

    let created = app.write("lib/fresh-value.ts", "export const freshValue = 'MARKER_FRESH_VALUE'\n");
    let task = dev.change(&[change(created, ChangeKind::Create)]).await;
    output(&task);
    assert_eq!(dev.missing(), MissingSet::default());
    dev.close().await.unwrap();
}

/// Plan nb-g40, Task 3 (R2): a failed import of a bare subpath of a linked package (a directory outside
/// `node_modules`, linked into it) records the package's canonical root and its `package.json`.
#[tokio::test]
async fn a_failed_import_of_a_bare_subpath_of_a_linked_package_records_its_root() {
    let app = App::new();
    let (modules, _) = modules_of_links(&app, "@x");
    app.write("linked-x/package.json", "{ \"name\": \"@x/linked\", \"version\": \"0.0.0\" }\n");
    app.write("linked-x/sub/old.ts", "export const old = 1\n");
    std::fs::create_dir(modules.join("@x")).unwrap();
    std::os::unix::fs::symlink(app.root.join("linked-x"), modules.join("@x/linked")).unwrap();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let notes = notes_importing(&app, "fresh", "@x/linked/sub/new");
    let task = dev.change(&[change(notes.clone(), ChangeKind::Update)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import"), "{found:#?}");
    let missing = dev.missing();
    let root = app.root.join("linked-x");
    assert_eq!(missing_roots(&missing), BTreeSet::from([root.clone()]));
    assert_eq!(missing.roots.get(&root), Some(&BTreeSet::from([notes.display().to_string()])));
    assert!(missing_paths(&missing).contains(&root.join("package.json")), "{:#?}", missing.paths);
    dev.close().await.unwrap();
}

/// Plan nb-g40, Task 3 (R2): a failed `#imports` import records the importer's package root and its `package.json`.
#[tokio::test]
async fn a_failed_hash_import_records_the_package_root() {
    let app = App::new();
    let manifest = app.read("package.json").replacen('{', "{\n    \"imports\": { \"#x/*\": \"./lib/x/*.ts\" },", 1);
    app.write("package.json", manifest);
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let notes = notes_importing(&app, "fresh", "#x/fresh");
    let task = dev.change(&[change(notes.clone(), ChangeKind::Update)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import"), "{found:#?}");
    let missing = dev.missing();
    assert_eq!(missing_roots(&missing), BTreeSet::from([app.root.clone()]));
    assert!(missing_paths(&missing).contains(&app.root.join("package.json")), "{:#?}", missing.paths);
    dev.close().await.unwrap();
}

/// The importers of each recorded path and root of `missing`, as a set.
fn missing_importers(missing: &MissingSet) -> BTreeSet<String> {
    missing.paths.values().chain(missing.roots.values()).flatten().cloned().collect()
}

/// Plan nb-g40, fix round of Task 3 (R3): a read of the importer again (the `transform` hook) drops the pairs of its
/// imports that are gone: a failed import of another name replaces the first.
#[tokio::test]
async fn a_read_of_the_importer_again_drops_its_record() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let original = app.read("app/notes/index.tsx");
    let notes = notes_importing(&app, "freshValue", "../../lib/fresh-value");
    errors(&dev.change(&[update(notes.clone())]).await);
    let lib = app.root.join("lib");
    assert!(missing_paths(&dev.missing()).contains(&lib.join("fresh-value.ts")), "{:#?}", dev.missing());
    app.write(
        "app/notes/index.tsx",
        format!("import {{ otherValue }} from '../../lib/other-value'\n{original}\nexport const usesOther = () => otherValue\n"),
    );
    errors(&dev.change(&[update(notes)]).await);
    let paths = missing_paths(&dev.missing());
    assert!(paths.contains(&lib.join("other-value.ts")) && !paths.contains(&lib.join("fresh-value.ts")), "{paths:#?}");
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R3): a `Delete` of an importer drops its pairs, and a `Delete` of a directory
/// drops the pairs of each importer below it.
#[tokio::test]
async fn a_deleted_importer_or_its_directory_drops_its_record() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let original = app.read("app/notes/index.tsx");
    let lib = app.root.join("lib");
    for (importer, deleted) in [("lib/broken.ts", "lib/broken.ts"), ("lib/sub/broken.ts", "lib/sub")] {
        let broken = app.write(importer, "import { freshValue } from './fresh-value'\nexport const broken = () => freshValue\n");
        app.write("app/notes/index.tsx", &original);
        let notes = notes_importing(&app, "broken", &format!("../../{}", importer.trim_end_matches(".ts")));
        errors(&dev.change(&[update(notes)]).await);
        let fresh = broken.parent().unwrap().join("fresh-value.ts");
        assert_eq!(dev.missing().paths.get(&fresh), Some(&BTreeSet::from([broken.display().to_string()])), "{importer}");
        let deleted = app.root.join(deleted);
        if deleted.is_dir() {
            std::fs::remove_dir_all(&deleted).unwrap();
        } else {
            std::fs::remove_file(&deleted).unwrap();
        }
        dev.change(&[change(deleted.clone(), ChangeKind::Delete)]).await;
        let missing = dev.missing();
        assert!(!missing_importers(&missing).contains(&broken.display().to_string()), "{importer}: {missing:#?}");
        assert!(!missing_paths(&missing).contains(&fresh), "{importer}: {missing:#?}");
    }
    assert!(!lib.join("sub").exists());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R3): a full build clears the record; it records again only what it resolves.
#[tokio::test]
async fn a_full_build_clears_the_record() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let original = app.read("app/notes/index.tsx");
    notes_importing(&app, "freshValue", "../../lib/fresh-value");
    errors(&dev.change(&[update(app.root.join("app/notes/index.tsx"))]).await);
    assert!(!dev.missing().is_empty());
    // The fix reaches the engine by the full build only.
    app.write("app/notes/index.tsx", &original);
    dev.full_build().await.unwrap();
    assert_eq!(dev.missing(), MissingSet::default());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R3): the pairs of an importer that leaves the graph (its importer drops the import)
/// go with the task that drops it, not at the next full build: they do not count against the cap.
#[tokio::test]
async fn an_importer_that_leaves_the_graph_leaves_the_record() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    let original = app.read("app/notes/index.tsx");
    let broken = app.write("lib/broken.ts", "import { freshValue } from './fresh-value'\nexport const broken = () => freshValue\n");
    let notes = notes_importing(&app, "broken", "../../lib/broken");
    errors(&dev.change(&[update(notes.clone())]).await);
    let fresh = app.root.join("lib/fresh-value.ts");
    assert_eq!(dev.missing().paths.get(&fresh), Some(&BTreeSet::from([broken.display().to_string()])));
    app.write("app/notes/index.tsx", &original);
    output(&dev.change(&[update(notes)]).await);
    assert_eq!(dev.missing(), MissingSet::default(), "the pairs of an importer that left the graph stayed");
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round 2 of Task 3 (R3): a module that a failed lazy compile first brought in (the route imports a
/// new `lib/helper.ts`, which imports a missing file) keeps its pair after a good task of another module, so that the
/// new file, made later, still repairs the route.
#[tokio::test]
async fn a_new_module_of_a_failed_lazy_compile_keeps_its_record_after_another_good_task() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let helper = app.write("lib/helper.ts", "import { freshValue } from './fresh-value'\nexport const helper = () => freshValue\n");
    notes_importing(&app, "helper", "../../lib/helper");
    assert!(dev.lazy(&app.id_of("app/notes/index.tsx"), "c1").await.is_err(), "the lazy compile of the broken route built");
    let fresh = app.root.join("lib/fresh-value.ts");
    let importers = BTreeSet::from([helper.display().to_string()]);
    assert_eq!(dev.missing().paths.get(&fresh), Some(&importers), "{:#?}", dev.missing());
    let index = app.write("app/index.tsx", home_page(&app, "MARKER_HOME_AFTER_LAZY"));
    output(&dev.change(&[update(index)]).await);
    assert_eq!(dev.missing().paths.get(&fresh), Some(&importers), "the pair of the new module went: {:#?}", dev.missing());
    let created = app.write("lib/fresh-value.ts", "export const freshValue = 'MARKER_FRESH_VALUE'\n");
    output(&dev.change(&[change(created, ChangeKind::Create)]).await);
    let route = visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    assert!(
        route.code.contains("MARKER_FRESH_VALUE") || route.output.files.values().any(|f| f.windows(18).any(|w| w == b"MARKER_FRESH_VALUE"))
    );
    assert_eq!(dev.missing(), MissingSet::default());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R3): a failed import of a lazy route that the page asked for stays in the record
/// after a good task of another module, so that the new file can still repair it.
#[tokio::test]
async fn a_failed_lazy_compile_keeps_its_record_after_another_good_task() {
    let app = App::new();
    let dev = start(&app).await;
    dev.register_client("c1").await;
    visit(&dev, &app, "app/index.tsx", "c1").await;
    let notes = notes_importing(&app, "freshValue", "../../lib/fresh-value");
    assert!(dev.lazy(&app.id_of("app/notes/index.tsx"), "c1").await.is_err(), "the lazy compile of the broken route built");
    let fresh = app.root.join("lib/fresh-value.ts");
    let importers = BTreeSet::from([notes.display().to_string()]);
    assert_eq!(dev.missing().paths.get(&fresh), Some(&importers), "{:#?}", dev.missing());
    let index = app.write("app/index.tsx", home_page(&app, "MARKER_HOME_AFTER_LAZY"));
    output(&dev.change(&[update(index)]).await);
    assert_eq!(dev.missing().paths.get(&fresh), Some(&importers), "{:#?}", dev.missing());
    dev.close().await.unwrap();
}

/// Plan nb-g40, Task 4 (R10): the session drops a `Create` of `lib/widget.ts` (no module uses it, no failed import asks
/// for it) and calls `note_dropped`. The next task of an importer edit resolves `../../lib/widget` again, as production
/// does: the file wins over the directory `lib/widget/`. A cached hit of the directory would keep `MARKER_DIR`.
#[tokio::test]
async fn a_dropped_create_of_a_shadowing_file_clears_the_resolver_cache() {
    let app = App::new();
    app.write("lib/widget/index.ts", "export const w = 'MARKER_DIR'\n");
    let notes = notes_importing(&app, "w", "../../lib/widget");
    let dev = start(&app).await;
    dev.register_client("c1").await;
    let route = visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    assert!(route.code.contains("MARKER_DIR"), "{}", route.code);

    app.write("lib/widget.ts", "export const w = 'MARKER_FILE'\n");
    dev.note_dropped();
    let edited = app.read("app/notes/index.tsx");
    app.write("app/notes/index.tsx", format!("{edited}export const edited = 'MARKER_EDITED'\n"));
    let task = dev.change(&[update(notes)]).await;
    let code = &patch_for(&task, "c1").code;
    let built = output(&task).files.values().any(|f| f.windows(11).any(|w| w == b"MARKER_FILE"));
    assert!(code.contains("MARKER_FILE") || built, "the importer edit kept the cached directory: {code}");
    dev.close().await.unwrap();
}

/// Plan nb-g40, Task 5 (R10): after a dropped `Create` of `lib/widget.ts`, the first visit of a route that imports
/// `lib/widget` (a lazy compile, no task) resolves it again, as production does: the chunk has the file.
#[tokio::test]
async fn a_dropped_create_then_a_lazy_route_takes_the_file() {
    let app = App::new();
    app.write("lib/widget/index.ts", "export const w = 'MARKER_DIR'\n");
    notes_importing(&app, "w", "../../lib/widget");
    let about = app.read("app/(info)/about.tsx");
    app.write("app/(info)/about.tsx", format!("import {{ w }} from '../../lib/widget'\n{about}\nexport const usesWidget = () => w\n"));
    let dev = start(&app).await;
    dev.register_client("c1").await;
    let notes = visit(&dev, &app, "app/notes/index.tsx", "c1").await;
    assert!(notes.code.contains("MARKER_DIR"), "{}", notes.code);

    app.write("lib/widget.ts", "export const w = 'MARKER_FILE'\n");
    dev.note_dropped();
    let about = visit(&dev, &app, "app/(info)/about.tsx", "c1").await;
    assert!(about.code.contains("MARKER_FILE"), "the lazy compile kept the cached directory: {}", about.code);
    dev.close().await.unwrap();
}
