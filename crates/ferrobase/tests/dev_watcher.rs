//! Fact U10 (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 7 and 22): the file watcher of
//! `ferrobase dev` as a change source. A write, a rename over a file, a delete and a file in a new directory each give
//! a batch that names the file; a write under `node_modules`, under a tagged directory or under an ignored directory
//! gives no change. Each test waits for the batch that names a file (an event), never for a time. The watcher is a real
//! file-system watcher: these tests run on Linux (inotify) and macOS (FSEvents).
use std::path::{Path, PathBuf};

use ferrobase::dev::change::{ChangeKind, ChangeSource, FileChange};
use ferrobase::dev::watcher::{WatchRoots, WatcherSource};
use ferrobase_sync::test_support::HANG_GUARD;

/// A temporary directory, by its canonical path (macOS reports `/private/var` for `/var`).
struct Dir {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Dir {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }

    /// Writes `text` to the file `relative` (and the directories above it) and returns its path.
    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn roots(&self) -> WatchRoots {
        WatchRoots { app: self.root.clone(), linked: Vec::new(), ignored: Vec::new() }
    }
}

/// Takes batches from `source` until one names `path`, and returns every change seen until then.
///
/// # Panics
///
/// When no batch names `path` within `HANG_GUARD` (a hang: the watcher never reported the file), or when the source
/// ended.
async fn batch_with(source: &mut WatcherSource, path: &Path) -> Vec<FileChange> {
    let mut seen: Vec<FileChange> = Vec::new();
    let waited = tokio::time::timeout(HANG_GUARD, async {
        while !seen.iter().any(|change| change.path == path) {
            let waiting = source.next().await.expect("the watcher ended");
            assert!(!waiting.is_empty(), "the source gave no batch");
            for batch in waiting {
                assert!(!batch.is_empty(), "the source gave an empty batch");
                seen.extend(batch);
            }
        }
    })
    .await;
    assert!(waited.is_ok(), "hang guard: the watcher gave no batch that names {}; it gave {seen:#?}", path.display());
    seen
}

fn has(changes: &[FileChange], path: &Path, kind: ChangeKind) -> bool {
    changes.iter().any(|change| change.path == path && change.kind == kind)
}

/// A write of a new file is a `Create`; a second write is an `Update`.
async fn a_write_names_the_file(poll: bool) {
    let dir = Dir::new();
    let mut source = WatcherSource::start(&dir.roots(), poll).unwrap();
    let a = dir.write("a.txt", "one");
    let changes = batch_with(&mut source, &a).await;
    assert!(has(&changes, &a, ChangeKind::Create), "{changes:#?}");
    // Other text of another length, so that the poll mode sees a change also on a coarse file time.
    dir.write("a.txt", "the second text");
    let changes = batch_with(&mut source, &a).await;
    assert!(has(&changes, &a, ChangeKind::Update), "{changes:#?}");
}

#[tokio::test]
async fn a_file_write_names_the_file() {
    a_write_names_the_file(false).await;
}

#[tokio::test]
async fn the_poll_mode_names_a_file() {
    a_write_names_the_file(true).await;
}

/// An editor that saves by rename: it writes a temporary file and renames it over the file.
#[tokio::test]
async fn a_rename_over_a_file_names_the_file() {
    let dir = Dir::new();
    let a = dir.write("a.txt", "one");
    let mut source = WatcherSource::start(&dir.roots(), false).unwrap();
    let temporary = dir.write("b.tmp", "two");
    std::fs::rename(&temporary, &a).unwrap();
    let changes = batch_with(&mut source, &a).await;
    assert!(changes.iter().any(|change| change.path == a && change.kind != ChangeKind::Delete), "{changes:#?}");
}

#[tokio::test]
async fn a_delete_names_the_file() {
    let dir = Dir::new();
    let a = dir.write("a.txt", "one");
    let mut source = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::remove_file(&a).unwrap();
    let changes = batch_with(&mut source, &a).await;
    assert!(has(&changes, &a, ChangeKind::Delete), "{changes:#?}");
}

#[tokio::test]
async fn a_file_in_a_new_directory_names_the_file() {
    let dir = Dir::new();
    let mut source = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::create_dir_all(dir.root.join("new/deep")).unwrap();
    let x = dir.write("new/deep/x.ts", "export const x = 1\n");
    let changes = batch_with(&mut source, &x).await;
    assert!(has(&changes, &x, ChangeKind::Create), "{changes:#?}");
}

#[tokio::test]
async fn a_write_under_node_modules_gives_no_batch() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.root.join("node_modules/p")).unwrap();
    let mut source = WatcherSource::start(&dir.roots(), false).unwrap();
    dir.write("node_modules/p/index.js", "export default 1\n");
    dir.write("node_modules/q/index.js", "export default 2\n");
    let after = dir.write("after.txt", "after");
    let changes = batch_with(&mut source, &after).await;
    assert!(changes.iter().all(|change| !change.path.components().any(|c| c.as_os_str() == "node_modules")), "{changes:#?}");
}

#[tokio::test]
async fn a_write_under_a_tagged_directory_gives_no_batch() {
    let dir = Dir::new();
    dir.write("cache/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n");
    let mut source = WatcherSource::start(&dir.roots(), false).unwrap();
    dir.write("cache/x", "x");
    let after = dir.write("after.txt", "after");
    let changes = batch_with(&mut source, &after).await;
    let cache = dir.root.join("cache");
    assert!(changes.iter().all(|change| !change.path.starts_with(&cache)), "{changes:#?}");

    // A directory that gets its tag after the start.
    let tag = dir.write("late/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n");
    dir.write("late/y", "y");
    let after = dir.write("after2.txt", "after");
    let changes = batch_with(&mut source, &after).await;
    let late = dir.root.join("late");
    assert!(changes.iter().all(|change| !change.path.starts_with(&late) || change.path == tag), "{changes:#?}");
}

#[tokio::test]
async fn a_write_in_an_ignored_directory_gives_no_batch() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.root.join("data")).unwrap();
    let roots = WatchRoots { ignored: vec![dir.root.join("data")], ..dir.roots() };
    let mut source = WatcherSource::start(&roots, false).unwrap();
    dir.write("data/db.sqlite", "rows");
    dir.write("data/web/index.html", "<html></html>");
    let after = dir.write("after.txt", "after");
    let changes = batch_with(&mut source, &after).await;
    let data = dir.root.join("data");
    assert!(changes.iter().all(|change| !change.path.starts_with(&data)), "{changes:#?}");
}

#[tokio::test]
async fn a_linked_directory_is_watched() {
    let dir = Dir::new();
    let other = Dir::new();
    let roots = WatchRoots { linked: vec![other.root.clone()], ..dir.roots() };
    let mut source = WatcherSource::start(&roots, false).unwrap();
    let schema = other.write("schema.ts", "export const schema = 1\n");
    let changes = batch_with(&mut source, &schema).await;
    assert!(has(&changes, &schema, ChangeKind::Create), "{changes:#?}");
}
