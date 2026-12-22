//! The help topics of a package, read from its help directory (plan 4e, Task 6: H4, H5, H6, H7 and H9). The parts that
//! read no file (H1 to H3, H8, H10, H11) are unit tests in `src/help/tests.rs`.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, HelpRead, read_help_topics};

fn write(root: &Path, relative: &str, text: &str) {
    let file = root.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn topic(title: &str, extra: &str, body: &str) -> String {
    format!("---\ntitle: {title}\nsummary: About {title}\n{extra}---\n{body}")
}

/// An app with the package `notes` (no help yet), by its canonical path.
fn app() -> (tempfile::TempDir, PathBuf) {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "packages/notes/package.json", "{}");
    (dir, root)
}

fn read(app: &Path) -> Result<HelpRead, BuildError> {
    read_help_topics(app, "notes", &app.join("packages/notes"), "help")
}

fn failure(result: Result<HelpRead, BuildError>) -> BuildError {
    result.expect_err("the help directory is refused")
}

#[test]
fn the_topic_id_and_files() {
    let (_dir, app) = app();
    write(&app, "packages/notes/help/getting-started.md", &topic("Start", "", "Body\n"));
    write(&app, "packages/notes/help/Intro.md", &topic("Intro", "", ""));
    write(&app, "packages/notes/help/notes.txt", "text");
    write(&app, "packages/notes/help/images/note.png", "png");
    write(&app, "packages/notes/help/more/x.md", &topic("X", "", ""));
    let error = failure(read(&app));
    assert_eq!(error.code(), "help_topic_invalid");
    assert!(error.to_string().contains("packages/notes/help/Intro.md"), "{error}");

    std::fs::remove_file(app.join("packages/notes/help/Intro.md")).unwrap();
    let found = read(&app).unwrap();
    assert_eq!(found.topics.len(), 1);
    assert_eq!(found.topics[0].topic, "getting-started");
    assert_eq!(found.image_files, ["images/note.png"]);
    let warnings: Vec<_> = found.warnings.iter().map(|w| (w.code.as_str(), w.file.as_deref())).collect();
    assert_eq!(
        warnings,
        [("help_file_ignored", Some("packages/notes/help/more/x.md")), ("help_file_ignored", Some("packages/notes/help/notes.txt"))]
    );
}

/// A topic names its file in the help directory that the manifest gives, so a check over the set names the real file.
#[test]
fn a_topic_has_its_file() {
    let (_dir, app) = app();
    write(&app, "packages/notes/docs/help/a.md", &topic("A", "", ""));
    let found = read_help_topics(&app, "notes", &app.join("packages/notes"), "docs/help").unwrap();
    assert_eq!(found.topics[0].file, "packages/notes/docs/help/a.md");
}

/// Ruling 31: a hidden file is ignored with a warning, also a `.md` file. A hidden directory and a `node_modules`
/// directory are not walked: one warning for the directory, none for its files (final pass of Task 7).
#[test]
fn a_hidden_file_is_ignored() {
    let (_dir, app) = app();
    write(&app, "packages/notes/help/a.md", &topic("A", "", ""));
    write(&app, "packages/notes/help/.draft.md", "not a topic");
    write(&app, "packages/notes/help/.cache/b.md", "not a topic");
    write(&app, "packages/notes/help/.cache/c.png", "png");
    write(&app, "packages/notes/help/images/node_modules/x/d.png", "png");
    write(&app, "packages/notes/help/images/node_modules/x/e.png", "png");
    let found = read(&app).unwrap();
    let ids: Vec<_> = found.topics.iter().map(|t| t.topic.as_str()).collect();
    assert_eq!(ids, ["a"]);
    assert!(found.image_files.is_empty(), "{:?}", found.image_files);
    let warnings: Vec<_> = found.warnings.iter().map(|w| (w.code.as_str(), w.file.as_deref())).collect();
    assert_eq!(
        warnings,
        [
            ("help_file_ignored", Some("packages/notes/help/.cache")),
            ("help_file_ignored", Some("packages/notes/help/.draft.md")),
            ("help_file_ignored", Some("packages/notes/help/images/node_modules")),
        ]
    );
    let messages: Vec<_> = found.warnings.iter().map(|w| w.message.as_str()).collect();
    assert!(messages[0].contains("directory") && messages[1].contains("file"), "{messages:?}");
}

#[test]
fn a_large_file_is_refused() {
    let (_dir, app) = app();
    write(&app, "packages/notes/help/big.md", &topic("Big", "", &"x".repeat(300 * 1024)));
    let error = failure(read(&app));
    assert_eq!(error.code(), "help_topic_invalid");
    assert!(error.to_string().contains("more than 256 KiB") && error.to_string().contains("packages/notes/help/big.md"), "{error}");
    write(&app, "packages/notes/help/big.md", &topic("Big", "", &"x".repeat(200 * 1024)));
    assert_eq!(read(&app).unwrap().topics.len(), 1);
}

#[test]
fn a_file_that_is_not_utf8_is_refused() {
    let (_dir, app) = app();
    let file = app.join("packages/notes/help/a.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, b"---\ntitle: \xff\nsummary: B\n---\n").unwrap();
    assert_eq!(failure(read(&app)).code(), "help_topic_invalid");
}

#[test]
fn topics_are_in_order() {
    let (_dir, app) = app();
    write(&app, "packages/notes/help/b.md", &topic("B", "order: 2\n", ""));
    write(&app, "packages/notes/help/a.md", &topic("A", "", ""));
    write(&app, "packages/notes/help/c.md", &topic("C", "order: 1\n", ""));
    write(&app, "packages/notes/help/d.md", &topic("D", "", ""));
    let ids: Vec<_> = read(&app).unwrap().topics.into_iter().map(|t| t.topic).collect();
    assert_eq!(ids, ["c", "b", "a", "d"]);
}

#[test]
fn an_empty_help_directory_warns() {
    let (_dir, app) = app();
    write(&app, "packages/notes/help/images/note.png", "png");
    let found = read(&app).unwrap();
    assert!(found.topics.is_empty());
    let codes: Vec<_> = found.warnings.iter().map(|w| (w.code.as_str(), w.file.as_deref())).collect();
    assert_eq!(codes, [("help_empty", Some("packages/notes/help"))]);
}

#[test]
fn a_missing_help_directory_is_an_io_error() {
    let (_dir, app) = app();
    assert_eq!(failure(read(&app)).code(), "io_error");
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_package_is_refused() {
    let (_dir, app) = app();
    write(&app, "outside.md", &topic("Outside", "", ""));
    write(&app, "packages/notes/help/ok.md", &topic("Ok", "", ""));
    std::os::unix::fs::symlink(app.join("outside.md"), app.join("packages/notes/help/escape.md")).unwrap();
    let error = failure(read(&app));
    assert_eq!(error.code(), "help_topic_invalid");
    assert!(error.to_string().contains("packages/notes/help/escape.md") && !error.to_string().contains("outside.md"), "{error}");
    std::fs::remove_file(app.join("packages/notes/help/escape.md")).unwrap();

    write(&app, "secret.png", "png");
    std::os::unix::fs::symlink(app.join("secret.png"), app.join("packages/notes/help/pic.png")).unwrap();
    let error = failure(read(&app));
    assert_eq!(error.code(), "help_image_invalid");
    assert!(error.to_string().contains("pic.png"), "{error}");
    std::fs::remove_file(app.join("packages/notes/help/pic.png")).unwrap();
    assert_eq!(read(&app).unwrap().topics.len(), 1);
}

#[test]
fn image_links_are_checked() {
    let (_dir, app) = app();
    write(&app, "packages/notes/help/images/note.png", "png");
    write(&app, "packages/notes/help/images/note.dark.png", "png");
    let body = "![n](images/note.png) ![n](./images/note.png) ![x](https://x.test/a.png) ![y](/a.png) `![z](../code.png)`\n";
    write(&app, "packages/notes/help/a.md", &topic("A", "", body));
    let found = read(&app).unwrap();
    assert_eq!(found.topics[0].images, ["images/note.png"]);
    assert_eq!(found.image_files, ["images/note.dark.png", "images/note.png"]);

    // A `.` part and a direct link to a dark file are paths below the help directory too.
    write(&app, "packages/notes/help/a.md", &topic("A", "", "![n](images/./note.png) ![d](images/note.dark.png)\n"));
    assert_eq!(read(&app).unwrap().topics[0].images, ["images/note.dark.png", "images/note.png"]);

    for bad in ["![n](../secret.png)", "![n](images/missing.png)", "![n](images/../../x.png)"] {
        write(&app, "packages/notes/help/a.md", &topic("A", "", &format!("{bad}\n")));
        let error = failure(read(&app));
        assert_eq!(error.code(), "help_image_invalid", "{bad}");
        assert!(error.to_string().contains("packages/notes/help/a.md"), "{error}");
    }
}

/// Final review of 4e, M4: the help files of an operator package (a directory outside the app, with no link in it) are
/// named in errors by the package-relative form `packages/<name>/…`, never by a path that climbs out of the app. Twin: a
/// directory that cannot be read is named the same way.
#[test]
fn an_operator_package_is_named_by_its_package() {
    let (_dir, root) = app();
    let app = root.join("app");
    write(&app, "package.json", "{}");
    let extra = root.join("data/packages/extra");
    write(&extra, "help/a.md", "no front matter");
    let error = failure(read_help_topics(&app, "extra", &extra, "help"));
    assert_eq!(error.code(), "help_topic_invalid", "{error}");
    let message = error.to_string();
    assert!(message.contains("packages/extra/help/a.md") && !message.contains("../"), "{message}");
    let error = failure(read_help_topics(&app, "extra", &root.join("data/packages/gone"), "help"));
    let message = error.to_string();
    assert!(message.contains("packages/extra") && !message.contains("../"), "{message}");
}
