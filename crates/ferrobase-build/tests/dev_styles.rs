//! The stylesheet of dev mode (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 9): `DevStyles` builds
//! the one stylesheet of the CSS files that the code imports, not minified and with its map, and does no work when the
//! digest of its inputs did not change.
use std::path::{Path, PathBuf};

use ferrobase_build::BuildError;
use ferrobase_build::dev::{DevStyles, DevStylesheet, StyleStep};

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn uniwind_fixture() -> PathBuf {
    let dir = manifest_dir().join("tests/fixture-uniwind");
    assert!(dir.join("node_modules/uniwind").is_dir(), "{} has no node_modules: run `pnpm install --frozen-lockfile` in it", dir.display());
    dir
}

/// Copies `from` to `to`, without any `node_modules` directory.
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

/// A copy of a fixture in a temporary directory, by its canonical path.
struct App {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl App {
    /// A copy of `tests/fixture-dev-styles` (plain Tailwind) with a link to the Tailwind of the uniwind fixture.
    fn plain() -> Self {
        let dir = ferrobase_testlog::private_tempdir();
        copy_tree(&manifest_dir().join("tests/fixture-dev-styles"), dir.path());
        std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
        std::os::unix::fs::symlink(uniwind_fixture().join("node_modules/tailwindcss"), dir.path().join("node_modules/tailwindcss"))
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }

    /// A copy of `tests/fixture-uniwind` with its own `node_modules`: a copy of uniwind (its build code reads its own
    /// files, which must be inside the app, as in `tests/tailwind.rs`), and a link to each other package.
    fn uniwind() -> Self {
        let dir = ferrobase_testlog::private_tempdir();
        copy_tree(&uniwind_fixture(), dir.path());
        let modules = dir.path().join("node_modules");
        std::fs::create_dir_all(&modules).unwrap();
        for entry in std::fs::read_dir(uniwind_fixture().join("node_modules")).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() == "uniwind" {
                copy_tree(&entry.path(), &modules.join("uniwind"));
            } else {
                std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
            }
        }
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.root.join(relative)).unwrap()
    }

    /// The CSS files of the plain fixture, in the import order of `app/_layout.tsx`.
    fn css_files(&self) -> Vec<PathBuf> {
        vec![self.root.join("global.css"), self.root.join("app/a.css")]
    }
}

fn changed(step: Result<StyleStep, BuildError>) -> DevStylesheet {
    match step {
        Ok(StyleStep::Changed(Some(sheet))) => sheet,
        Ok(StyleStep::Changed(None)) => panic!("no stylesheet"),
        Ok(StyleStep::Unchanged) => panic!("unchanged; a change was expected"),
        Err(error) => panic!("the step failed: {error}"),
    }
}

fn unchanged(step: Result<StyleStep, BuildError>) {
    match step {
        Ok(StyleStep::Unchanged) => {}
        Ok(StyleStep::Changed(_)) => panic!("changed; no change was expected"),
        Err(error) => panic!("the step failed: {error}"),
    }
}

fn code(sheet: &DevStylesheet) -> String {
    String::from_utf8(sheet.code.clone()).unwrap()
}

#[tokio::test]
async fn the_first_run_gives_a_named_stylesheet_that_is_not_minified() {
    let app = App::plain();
    let sheet = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    let hash = sheet.name.strip_prefix("app-").and_then(|rest| rest.strip_suffix(".css")).unwrap_or_else(|| panic!("{}", sheet.name));
    assert_eq!(hash.len(), 16, "{}", sheet.name);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{}", sheet.name);
    let text = code(&sheet);
    assert!(text.contains(".a {\n"), "not minified, with the rule of the fixture:\n{text}");
    assert!(text.contains("red"), "{text}");
    assert!(text.contains(".text-center"), "the class of app/index.tsx:\n{text}");
    let (map_name, map) = sheet.map.as_ref().expect("a map");
    assert_eq!(map_name, &format!("{}.map", sheet.name));
    assert!(String::from_utf8_lossy(map).contains("app/a.css"));
    assert!(text.trim_end().ends_with(&format!("/*# sourceMappingURL={map_name} */")), "{text}");
    assert_eq!(sheet.scan_dirs, vec![app.root.join("app"), app.root.join("lib")]);
    assert!(sheet.read.contains(&app.root.join("app/a.css")), "{:?}", sheet.read);
}

#[tokio::test]
async fn equal_inputs_give_unchanged() {
    let app = App::plain();
    let mut styles = DevStyles::default();
    changed(styles.run(&app.root, &app.css_files()).await);
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

#[tokio::test]
async fn a_changed_rule_gives_a_new_name() {
    let app = App::plain();
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    // A color that Lightning CSS prints as written (it prints `blue` as `#00f`).
    app.write("app/a.css", &app.read("app/a.css").replace("red", "#123457"));
    let second = changed(styles.run(&app.root, &app.css_files()).await);
    assert_ne!(first.name, second.name);
    assert!(code(&second).contains("#123457"), "{}", code(&second));
}

#[tokio::test]
async fn a_new_class_in_a_component_gives_the_rule() {
    let app = App::plain();
    let mut styles = DevStyles::default();
    changed(styles.run(&app.root, &app.css_files()).await);
    app.write("app/x.tsx", "export const X = () => <div class=\"mt-[13px]\" />\n");
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&sheet).contains("13px"), "{}", code(&sheet));
    // Other text with the same classes: no work.
    app.write("app/x.tsx", "// Other text.\nexport const X = () => <div class=\"mt-[13px]\" />\n");
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

#[tokio::test]
async fn an_import_target_is_an_input() {
    let app = App::plain();
    app.write("app/part.css", ".p {\n    color: green;\n}\n");
    app.write("app/a.css", &format!("@import \"./part.css\";\n{}", app.read("app/a.css")));
    let mut styles = DevStyles::default();
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(sheet.read.contains(&app.root.join("app/part.css")), "{:?}", sheet.read);
    app.write("app/part.css", ".p {\n    color: purple;\n}\n");
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&sheet).contains("purple"), "{}", code(&sheet));
}

#[tokio::test]
async fn a_css_error_then_its_fix() {
    let app = App::plain();
    let mut styles = DevStyles::default();
    let good = changed(styles.run(&app.root, &app.css_files()).await);
    app.write("app/a.css", ".a { color: }}\n");
    let error = styles.run(&app.root, &app.css_files()).await.expect_err("a CSS error");
    // Lightning CSS names the place where the input ended: the line after the broken rule.
    assert!(matches!(&error, BuildError::Css { file, line: 2, .. } if file == "app/a.css"), "{error:?}");
    app.write("app/a.css", ".a {\n    color: orange;\n}\n");
    let fixed = changed(styles.run(&app.root, &app.css_files()).await);
    assert_ne!(fixed.name, good.name);
    app.write("app/a.css", ".a { color: }}\n");
    assert!(styles.run(&app.root, &app.css_files()).await.is_err());
    // The bytes from before the error: the last good stylesheet is the right one.
    app.write("app/a.css", ".a {\n    color: orange;\n}\n");
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

#[tokio::test]
async fn no_css_file_gives_changed_none_once() {
    let app = App::plain();
    let mut styles = DevStyles::default();
    assert!(matches!(styles.run(&app.root, &[]).await, Ok(StyleStep::Changed(None))));
    unchanged(styles.run(&app.root, &[]).await);
}

#[tokio::test]
async fn a_missing_url_target_is_an_error() {
    let app = App::plain();
    app.write("app/a.css", ".a {\n    background: url(./nope.png);\n}\n");
    let error = DevStyles::default().run(&app.root, &app.css_files()).await.expect_err("an error");
    assert!(matches!(&error, BuildError::Css { file, .. } if file == "app/a.css"), "{error:?}");
}

#[tokio::test]
async fn a_url_asset_is_in_the_stylesheet() {
    let app = App::plain();
    std::fs::write(app.root.join("app/bg.png"), [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]).unwrap();
    app.write("app/a.css", ".a {\n    background: url(./bg.png);\n}\n");
    let sheet = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    let names: Vec<&String> = sheet.assets.keys().collect();
    assert!(names.iter().any(|name| name.starts_with("assets/bg-")), "{names:?}");
}

#[tokio::test]
async fn a_uniwind_entry_runs_the_adapter_again_only_for_a_css_change() {
    let app = App::uniwind();
    let entry = app.root.join("global.css");
    let mut styles = DevStyles::default();
    let sheet = changed(styles.run(&app.root, std::slice::from_ref(&entry)).await);
    let expected = ferrobase_build::tailwind_entry_css(&app.root, &entry, false).await.unwrap();
    assert_eq!(sheet.warnings.iter().map(|w| w.message.clone()).collect::<Vec<_>>(), expected.warnings);
    unchanged(styles.run(&app.root, std::slice::from_ref(&entry)).await);

    app.write("global.css", &app.read("global.css").replace("--color-brand: #2563eb;", "--color-brand: #123456;"));
    let sheet = changed(styles.run(&app.root, std::slice::from_ref(&entry)).await);
    assert!(code(&sheet).contains("#123456"), "the new value of the theme variable");

    app.write("app/dev.tsx", "export const D = () => <div className=\"mt-[17px]\" />\n");
    let sheet = changed(styles.run(&app.root, std::slice::from_ref(&entry)).await);
    assert!(code(&sheet).contains("17px"), "the rule of the new class");
    unchanged(styles.run(&app.root, std::slice::from_ref(&entry)).await);
}

/// Dev mode loads each route file (each layout too) when a page opens it, so the first build of a uniwind app has no CSS
/// file yet: that is no stylesheet, not the error of an app with no uniwind entry. The entry then comes with the
/// route that imports it.
#[tokio::test]
async fn a_uniwind_app_with_no_css_file_yet_has_no_stylesheet() {
    let app = App::uniwind();
    let mut styles = DevStyles::default();
    match styles.run(&app.root, &[]).await {
        Ok(StyleStep::Changed(None) | StyleStep::Unchanged) => {}
        other => panic!("{:?}", other.map(|_| "a stylesheet")),
    }
    let entry = app.root.join("global.css");
    changed(styles.run(&app.root, std::slice::from_ref(&entry)).await);
}

/// The first CSS file that a page loads need not be uniwind's entry (the entry is imported by a nested layout that no
/// page opened yet): the production build, which reads each route, builds such an app, so dev must too. The entry rule
/// applies when the entry's CSS is part of the build.
#[tokio::test]
async fn a_uniwind_app_whose_first_css_file_is_not_the_entry_has_a_stylesheet() {
    let app = App::uniwind();
    let plain = app.root.join("plain.css");
    std::fs::write(&plain, ".plain-rule { color: rgb(1, 2, 3); }\n").unwrap();
    let mut styles = DevStyles::default();
    let sheet = changed(styles.run(&app.root, std::slice::from_ref(&plain)).await);
    assert!(String::from_utf8_lossy(&sheet.code).contains("plain-rule"));
    let entry = app.root.join("global.css");
    changed(styles.run(&app.root, &[plain, entry]).await);
}

/// The bytes of a small PNG file.
const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Review of Task 13, s1: the bytes of a `url()` target change, and no CSS text does: the stylesheet names the new
/// asset.
#[tokio::test]
async fn s1_a_changed_url_target_gives_a_new_asset() {
    let app = App::plain();
    std::fs::write(app.root.join("app/bg.png"), PNG).unwrap();
    app.write("app/a.css", ".a {\n    background: url(./bg.png);\n}\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    std::fs::write(app.root.join("app/bg.png"), [&PNG[..], &[1, 2, 3]].concat()).unwrap();
    let second = changed(styles.run(&app.root, &app.css_files()).await);
    assert_ne!(second.assets.keys().collect::<Vec<_>>(), first.assets.keys().collect::<Vec<_>>());
    assert_ne!(second.name, first.name, "the text names the new asset");
}

/// Review of Task 13, s2: the `url()` target is deleted: the error of a missing target, as at the first run.
#[tokio::test]
async fn s2_a_deleted_url_target_is_an_error() {
    let app = App::plain();
    std::fs::write(app.root.join("app/bg.png"), PNG).unwrap();
    app.write("app/a.css", ".a {\n    background: url(./bg.png);\n}\n");
    let mut styles = DevStyles::default();
    changed(styles.run(&app.root, &app.css_files()).await);
    std::fs::remove_file(app.root.join("app/bg.png")).unwrap();
    let step = styles.run(&app.root, &app.css_files()).await;
    assert!(matches!(&step, Err(BuildError::Css { file, .. }) if file == "app/a.css"), "{step:?}");
}

/// Review of Task 13, s3: a stylesheet of a package that an `@import` reads is an input.
#[tokio::test]
async fn s3_a_changed_package_stylesheet_gives_its_rule() {
    let app = App::plain();
    app.write("node_modules/pkg/package.json", "{\"name\":\"pkg\",\"version\":\"1.0.0\",\"style\":\"s.css\"}");
    app.write("node_modules/pkg/s.css", ".p { color: #111111; }\n");
    app.write("app/a.css", "@import \"pkg/s.css\";\n.a { color: red; }\n");
    let mut styles = DevStyles::default();
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&sheet).contains("#111"), "{}", code(&sheet));
    app.write("node_modules/pkg/s.css", ".p { color: #222222; }\n");
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&sheet).contains("#222"), "{}", code(&sheet));
}

/// Review of Task 13: a write after the step read a file, before the step made its digest, is seen at the next run.
/// The digest is of the bytes that the step read, not of the bytes on disk after it.
#[tokio::test]
async fn a_write_while_the_step_runs_is_seen_at_the_next_run() {
    let app = App::plain();
    app.write("app/a.css", ".a { color: #123456; }\n");
    let mut styles = DevStyles::default();
    let file = app.root.join("app/a.css");
    styles.on_built(move || std::fs::write(&file, ".a { color: #654321; }\n").unwrap());
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&sheet).contains("#123456"), "the step read the text before the write: {}", code(&sheet));
    let sheet = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&sheet).contains("#654321"), "{}", code(&sheet));
}

/// Review of Task 14, q7: a link of the app that `url()` names gets another target. The digest names the file by the
/// path that the CSS wrote, not only by its target, so the run builds, and gives the asset of the new target.
#[tokio::test]
async fn q7_a_url_target_link_with_a_new_target_gives_its_asset() {
    let app = App::plain();
    std::fs::create_dir_all(app.root.join("img")).unwrap();
    std::fs::write(app.root.join("img/a.png"), PNG).unwrap();
    std::fs::write(app.root.join("img/b.png"), [&PNG[..], &[7, 7]].concat()).unwrap();
    std::os::unix::fs::symlink(app.root.join("img/a.png"), app.root.join("app/bg.png")).unwrap();
    app.write("app/a.css", ".a { background: url(./bg.png); }\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    unchanged(styles.run(&app.root, &app.css_files()).await);
    std::fs::remove_file(app.root.join("app/bg.png")).unwrap();
    std::os::unix::fs::symlink(app.root.join("img/b.png"), app.root.join("app/bg.png")).unwrap();
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    let fresh = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    assert_ne!(after.assets, first.assets);
    assert_eq!(after.assets, fresh.assets);
    // A later write of the new target is seen too.
    std::fs::write(app.root.join("img/b.png"), [&PNG[..], &[8]].concat()).unwrap();
    let last = changed(styles.run(&app.root, &app.css_files()).await);
    assert_ne!(last.assets, after.assets);
}

/// Review of Task 14: the same for a link that an `@import` names.
#[tokio::test]
async fn an_import_link_with_a_new_target_gives_its_rules() {
    let app = App::plain();
    app.write("css/one.css", ".i { color: #111111; }\n");
    app.write("css/two.css", ".i { color: #222222; }\n");
    std::os::unix::fs::symlink(app.root.join("css/one.css"), app.root.join("app/part.css")).unwrap();
    app.write("app/a.css", "@import './part.css';\n.a { color: red; }\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&first).contains("#111"), "{}", code(&first));
    std::fs::remove_file(app.root.join("app/part.css")).unwrap();
    std::os::unix::fs::symlink(app.root.join("css/two.css"), app.root.join("app/part.css")).unwrap();
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&after).contains("#222"), "{}", code(&after));
}

/// Review of Task 17 (probe r1): a link to a file gets a new target with the same bytes, but the relative `@import`
/// of the new target names another file. The digest holds where each path led, so the run builds again.
#[tokio::test]
async fn a_nested_import_through_a_file_link_follows_the_new_target() {
    let app = App::plain();
    app.write("one/part.css", "@import './inner.css';\n");
    app.write("one/inner.css", ".i { color: #111111; }\n");
    app.write("two/part.css", "@import './inner.css';\n");
    app.write("two/inner.css", ".i { color: #222222; }\n");
    std::os::unix::fs::symlink(app.root.join("one/part.css"), app.root.join("app/part.css")).unwrap();
    app.write("app/a.css", "@import './part.css';\n.a { color: red; }\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&first).contains("#111"), "{}", code(&first));
    unchanged(styles.run(&app.root, &app.css_files()).await);
    std::fs::remove_file(app.root.join("app/part.css")).unwrap();
    std::os::unix::fs::symlink(app.root.join("two/part.css"), app.root.join("app/part.css")).unwrap();
    let fresh = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    assert!(code(&fresh).contains("#222"), "fresh: {}", code(&fresh));
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&after).contains("#222"), "{}", code(&after));
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

/// Review of Task 17 (probe r2): a link to a directory gets a new target; the `url()` of the CSS file in it names a
/// file beside it, which has other bytes in the new target.
#[tokio::test]
async fn a_url_beside_a_css_file_in_a_linked_directory_follows_the_new_target() {
    let app = App::plain();
    app.write("one/part.css", ".p { background: url(./bg.png); }\n");
    std::fs::write(app.root.join("one/bg.png"), PNG).unwrap();
    app.write("two/part.css", ".p { background: url(./bg.png); }\n");
    std::fs::write(app.root.join("two/bg.png"), [&PNG[..], &[9, 9]].concat()).unwrap();
    std::os::unix::fs::symlink(app.root.join("one"), app.root.join("app/d")).unwrap();
    app.write("app/a.css", "@import './d/part.css';\n.a { color: red; }\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    unchanged(styles.run(&app.root, &app.css_files()).await);
    std::fs::remove_file(app.root.join("app/d")).unwrap();
    std::os::unix::fs::symlink(app.root.join("two"), app.root.join("app/d")).unwrap();
    let fresh = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    assert_ne!(fresh.assets, first.assets, "a fresh run gives the new asset");
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert_eq!(after.assets, fresh.assets);
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

/// The session runs the step in a task of its own (Task 23), so the future of `run` must be `Send`.
#[tokio::test]
async fn a_run_can_run_in_a_task() {
    let app = App::plain();
    let files = app.css_files();
    let root = app.root.clone();
    let sheet = ferrobase_spawn::spawn(async move { DevStyles::default().run(&root, &files).await }).await.unwrap();
    changed(sheet);
}

fn relink(app: &App, link: &str, target: &str) {
    std::fs::remove_file(app.root.join(link)).unwrap();
    std::os::unix::fs::symlink(app.root.join(target), app.root.join(link)).unwrap();
}

/// Three links: `app/part.css` -> `l1/part.css` -> `l2/part.css` -> `one/part.css`, which imports `./inner.css`.
fn chain_of_three_links(app: &App) {
    app.write("one/part.css", "@import './inner.css';\n");
    app.write("one/inner.css", ".i { color: #111111; }\n");
    app.write("two/part.css", "@import './inner.css';\n");
    app.write("two/inner.css", ".i { color: #222222; }\n");
    std::fs::create_dir_all(app.root.join("l1")).unwrap();
    std::fs::create_dir_all(app.root.join("l2")).unwrap();
    std::os::unix::fs::symlink(app.root.join("one/part.css"), app.root.join("l2/part.css")).unwrap();
    std::os::unix::fs::symlink(app.root.join("l2/part.css"), app.root.join("l1/part.css")).unwrap();
    std::os::unix::fs::symlink(app.root.join("l1/part.css"), app.root.join("app/part.css")).unwrap();
}

/// Review of Task 18 (probe r6): a link to a directory holds a file link; the file link gets a new target with the
/// same bytes, whose `url()` names a file with other bytes.
#[tokio::test]
async fn a_file_link_in_a_linked_directory_follows_the_new_target() {
    let app = App::plain();
    app.write("one/part.css", "@import './inner.css';\n");
    app.write("x1/inner.css", ".p { background: url(./bg.png); }\n");
    std::fs::write(app.root.join("x1/bg.png"), PNG).unwrap();
    app.write("x2/inner.css", ".p { background: url(./bg.png); }\n");
    std::fs::write(app.root.join("x2/bg.png"), [&PNG[..], &[7, 7]].concat()).unwrap();
    std::os::unix::fs::symlink(app.root.join("x1/inner.css"), app.root.join("one/inner.css")).unwrap();
    std::os::unix::fs::symlink(app.root.join("one"), app.root.join("app/d")).unwrap();
    app.write("app/a.css", "@import './d/part.css';\n.a { color: red; }\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    unchanged(styles.run(&app.root, &app.css_files()).await);
    relink(&app, "one/inner.css", "x2/inner.css");
    let fresh = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    assert_ne!(fresh.assets, first.assets, "a fresh run gives the new asset");
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert_eq!(after.assets, fresh.assets);
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

/// Review of Task 18 (probe r7): the last link of a chain of three gets a new target with the same bytes.
#[tokio::test]
async fn the_last_link_of_a_chain_of_three_follows_the_new_target() {
    let app = App::plain();
    chain_of_three_links(&app);
    app.write("app/a.css", "@import './part.css';\n.a { color: red; }\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&first).contains("#111"), "{}", code(&first));
    unchanged(styles.run(&app.root, &app.css_files()).await);
    relink(&app, "l2/part.css", "two/part.css");
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&after).contains("#222"), "{}", code(&after));
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

/// Review of Task 18 (probe r8): the CSS file that code imports is a link. Its imports resolve from the directory of
/// its target, as for any other link; a new target with the same bytes is a change.
#[tokio::test]
async fn an_imported_css_file_that_is_a_link_resolves_from_its_target() {
    let app = App::plain();
    app.write("one/a.css", "@import './inner.css';\n");
    app.write("one/inner.css", ".i { color: #111111; }\n");
    app.write("two/a.css", "@import './inner.css';\n");
    app.write("two/inner.css", ".i { color: #222222; }\n");
    std::fs::remove_file(app.root.join("app/a.css")).unwrap();
    std::os::unix::fs::symlink(app.root.join("one/a.css"), app.root.join("app/a.css")).unwrap();
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&first).contains("#111"), "{}", code(&first));
    unchanged(styles.run(&app.root, &app.css_files()).await);
    relink(&app, "app/a.css", "two/a.css");
    let fresh = changed(DevStyles::default().run(&app.root, &app.css_files()).await);
    assert!(code(&fresh).contains("#222"), "fresh: {}", code(&fresh));
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&after).contains("#222"), "{}", code(&after));
    unchanged(styles.run(&app.root, &app.css_files()).await);
}

/// Review of Task 18 (probe r9): a CSS file in a linked directory imports `../x.css`. The path as the step read it is
/// the key, so a run with no change is `Unchanged`, and a write of the file that was read is a change.
#[tokio::test]
async fn a_parent_import_from_a_linked_directory_is_unchanged_until_its_file_changes() {
    let app = App::plain();
    app.write("shared/s/b.css", "@import '../x.css';\n");
    app.write("shared/x.css", ".x { color: #333333; }\n");
    app.write("app/x.css", ".x { color: #444444; }\n");
    std::os::unix::fs::symlink(app.root.join("shared/s"), app.root.join("app/s")).unwrap();
    let files = vec![app.root.join("global.css"), app.root.join("app/s/b.css")];
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &files).await);
    assert!(code(&first).contains("#333") && !code(&first).contains("#444"), "{}", code(&first));
    unchanged(styles.run(&app.root, &files).await);
    unchanged(styles.run(&app.root, &files).await);
    std::fs::write(app.root.join("shared/x.css"), ".x { color: #555555; }\n").unwrap();
    let after = changed(styles.run(&app.root, &files).await);
    assert!(code(&after).contains("#555"), "{}", code(&after));
}

/// Review of Task 18 (probe r10): the Tailwind entry imports through a chain of three links; the file at the end
/// imports `./inner.css`, which resolves from its directory, as in the CSS step.
#[tokio::test]
async fn a_tailwind_import_through_a_chain_of_links_resolves_from_its_target() {
    let app = App::plain();
    chain_of_three_links(&app);
    app.write("global.css", "@import 'tailwindcss';\n@import './app/part.css';\n");
    let mut styles = DevStyles::default();
    let first = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&first).contains("#111"), "{}", code(&first));
    unchanged(styles.run(&app.root, &app.css_files()).await);
    relink(&app, "l2/part.css", "two/part.css");
    let after = changed(styles.run(&app.root, &app.css_files()).await);
    assert!(code(&after).contains("#222"), "{}", code(&after));
    unchanged(styles.run(&app.root, &app.css_files()).await);
}
