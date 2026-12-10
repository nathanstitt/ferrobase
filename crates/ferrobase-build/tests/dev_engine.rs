//! `DevWeb`, the web engine of `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 9 and
//! 10): its tasks, its clients, the observer client that says what a page would get, and its lazy compiles.
use std::path::{Path, PathBuf};

use ferrobase_build::Diagnostic;
use ferrobase_build::dev::{
    ChangeKind, ClientUpdate, DevOptions, DevOutput, DevWeb, FileChange, LazyChunk, LazyError, OBSERVER, PageChange, Patch, Task,
};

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

    /// The proxy id of the lazy route `file` (relative to the app).
    fn id_of(&self, file: &str) -> String {
        format!("{}/{file}?rolldown-lazy=1", self.root.display())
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
    String::from_utf8(bytes.clone()).unwrap()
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
    let modules = app.root.join("node_modules");
    let example = std::fs::read_link(&modules).unwrap();
    std::fs::remove_file(&modules).unwrap();
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(&example).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != name {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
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

/// No page is connected: the task gives no update, and `page_change` is what a page would get, from the observer
/// client.
///
/// The observer holds the modules of the first build only: no app module, because the routes are lazy and the
/// observer asks for none (the ruling of Task 2 for Task 12: no route is compiled at the start). So a change of a
/// route module with no page gives `None`. A module of the first build is a module of a package: here the refresh
/// runtime, which the preamble of Fast Refresh imports, in a copy of the package that the test can change. Its
/// change gives `Code`; the same bytes then give `None`, because the observer's patch was reported as run.
#[tokio::test]
async fn with_no_page_the_task_says_what_a_page_would_get() {
    let app = App::new();
    let refresh = own_package(&app, "react-refresh");
    let (dev, first) = DevWeb::start(&app.root, DevOptions { fast_refresh: true, ..DevOptions::default() }).await.unwrap();
    output(&first);
    let index = app.write("app/index.tsx", home_page(&app, "ENGINE_NO_PAGE"));
    let task = dev.change(&[update(index)]).await;
    output(&task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::None));

    let runtime = refresh.join("runtime.js");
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
    let refresh = own_package(&app, "react-refresh");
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
    let runtime = refresh.join("runtime.js");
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
