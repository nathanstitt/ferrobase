//! Fact U10 (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 7 and 22): the file watcher of
//! `ferrobase dev` as a change source. A write, a rename over a file, a delete and a file in a new directory each give
//! a batch that names the file; a write under `node_modules`, under a tagged directory or under an ignored directory
//! gives no change. Each test waits for the batch that names a file (an event), never for a time. The watcher is a real
//! file-system watcher: these tests run on Linux (inotify) and macOS (FSEvents).
use std::collections::BTreeSet;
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
        let dir = ferrobase_testlog::private_tempdir();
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
        WatchRoots { app: self.root.clone(), linked: Vec::new(), companions: Vec::new(), inside: Vec::new(), ignored: Vec::new() }
    }
}

/// Takes batches from `source` until one names `path`, and returns every change seen until then.
///
/// # Panics
///
/// When no batch names `path` within `HANG_GUARD` (a hang: the watcher never reported the file), or when the source
/// ended.
async fn batch_with(source: &mut WatcherSource, path: &Path) -> Vec<FileChange> {
    batch_with_all(source, &[path.to_path_buf()]).await
}

/// Takes batches from `source` until each of `paths` was named, and returns every change seen until then.
///
/// # Panics
///
/// As `batch_with`.
async fn batch_with_all(source: &mut WatcherSource, paths: &[PathBuf]) -> Vec<FileChange> {
    let mut seen: Vec<FileChange> = Vec::new();
    let all_named = |seen: &[FileChange]| paths.iter().all(|path| seen.iter().any(|change| change.path == *path));
    let waited = tokio::time::timeout(HANG_GUARD, async {
        while !all_named(&seen) {
            let waiting = source.next().await.expect("the watcher ended");
            assert!(!waiting.is_empty(), "the source gave no batch");
            for batch in waiting {
                assert!(!batch.is_empty(), "the source gave an empty batch");
                seen.extend(batch);
            }
        }
    })
    .await;
    assert!(waited.is_ok(), "hang guard: the watcher gave no batch that names each of {paths:#?}; it gave {seen:#?}");
    seen
}

fn kinds(changes: &[FileChange], path: &Path) -> Vec<ChangeKind> {
    changes.iter().filter(|change| change.path == path).map(|change| change.kind).collect()
}

fn has(changes: &[FileChange], path: &Path, kind: ChangeKind) -> bool {
    changes.iter().any(|change| change.path == path && change.kind == kind)
}

/// A write of a new file is a `Create`; a second write is an `Update`.
async fn a_write_names_the_file(poll: bool) {
    let dir = Dir::new();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), poll).unwrap();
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
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    let temporary = dir.write("b.tmp", "two");
    std::fs::rename(&temporary, &a).unwrap();
    let changes = batch_with(&mut source, &a).await;
    assert!(changes.iter().any(|change| change.path == a && change.kind != ChangeKind::Delete), "{changes:#?}");
}

#[tokio::test]
async fn a_delete_names_the_file() {
    let dir = Dir::new();
    let a = dir.write("a.txt", "one");
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::remove_file(&a).unwrap();
    let changes = batch_with(&mut source, &a).await;
    assert!(has(&changes, &a, ChangeKind::Delete), "{changes:#?}");
}

#[tokio::test]
async fn a_file_in_a_new_directory_names_the_file() {
    let dir = Dir::new();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::create_dir_all(dir.root.join("new/deep")).unwrap();
    let x = dir.write("new/deep/x.ts", "export const x = 1\n");
    let changes = batch_with(&mut source, &x).await;
    assert!(has(&changes, &x, ChangeKind::Create), "{changes:#?}");
}

/// A burst of new directories and files, which defects of the libraries lost (the patches in `third-party/`):
/// - Linux: the race of `rolldown-notify` 11.0.1: the inotify thread gives the event of a new directory to the handler
///   and adds the watch of the directory only after it read every event that waits. The handler walks the new
///   directory when it maps the event; a file written after that walk and before the watch gave no event at all.
/// - Linux, a slow machine (CI): the inotify queue overflows in the burst. The rescan of the overflow has no path, and
///   `rolldown_fs_watcher` dropped it; a new directory whose event was lost got no watch.
/// - macOS: FSEvents drops events in such a burst and says so with one "rescan" event, which `rolldown_fs_watcher`
///   1.3.2 dropped. The rescan comes some 200 to 500 ms after the burst, later than the events of files written after
///   the burst, so the test waits for each file, not for a last file.
///
/// Many new directories, made by several threads at once, make the window wide. Then each thread writes one file in
/// each of its directories. Each file must be named; the wait ends at the hang guard, and the files that no change
/// named are then the missed ones. Without the inotify patch, one round of 4000 files missed files in 3 of 10 runs
/// on Linux (10 to 177 files), so the test runs `ROUNDS` rounds.
#[tokio::test]
async fn a_file_in_each_of_many_new_directories_is_named() {
    const ROUNDS: usize = 8;
    let mut missed = Vec::new();
    for _ in 0..ROUNDS {
        missed.extend(missed_files_of_new_directories().await);
    }
    assert!(missed.is_empty(), "the watcher missed {} files in {ROUNDS} rounds, the first: {:?}", missed.len(), missed.first());
}

/// One round of `a_file_in_each_of_many_new_directories_is_named`: the files that no change named.
async fn missed_files_of_new_directories() -> Vec<PathBuf> {
    const THREADS: usize = 8;
    const DIRECTORIES: usize = 500;
    let dir = Dir::new();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    let in_threads = |make: fn(&Path, usize, usize) -> PathBuf| -> Vec<PathBuf> {
        let threads: Vec<_> = (0..THREADS)
            .map(|thread| {
                let root = dir.root.clone();
                ferrobase_log::spawn_thread(move || (0..DIRECTORIES).map(|i| make(&root, thread, i)).collect::<Vec<_>>())
            })
            .collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
    };
    in_threads(|root, thread, i| {
        let path = root.join(format!("t{thread}d{i}"));
        std::fs::create_dir(&path).unwrap();
        path
    });
    let files = in_threads(|root, thread, i| {
        let path = root.join(format!("t{thread}d{i}/x.ts"));
        std::fs::write(&path, "export const x = 1\n").unwrap();
        path
    });
    missed(&mut source, files).await
}

/// The files of `paths` that no `Create` or `Update` named. The wait ends when each file was named; a file that is
/// never named is a hang, which the guard ends: the files that wait then are the missed ones. A `Delete` names no
/// file that exists.
async fn missed(source: &mut WatcherSource, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut waiting: BTreeSet<PathBuf> = paths.into_iter().collect();
    let _ = tokio::time::timeout(HANG_GUARD, async {
        while !waiting.is_empty() {
            for batch in source.next().await.expect("the watcher ended") {
                for change in batch {
                    if matches!(change.kind, ChangeKind::Create | ChangeKind::Update) {
                        waiting.remove(&change.path);
                    }
                }
            }
        }
    })
    .await;
    waiting.into_iter().collect()
}

/// Review of Task 13, w1 and w2: a directory that is removed (or renamed away) and made again at the same path at once
/// (`rm -rf gen && mkdir gen`, a `git checkout`). A first file in each new directory is named by an event or by the
/// walk of the new directory; a second file, written after that, only by an event of the new directory's watch. The
/// inotify patch first added the new watch, and then its deferred removal of the old directory took the new watch
/// away: no later write in the directory gave an event.
async fn missed_files_of_directories_made_again(rename: bool) -> (Vec<PathBuf>, Vec<PathBuf>) {
    const DIRECTORIES: usize = 300;
    let dir = Dir::new();
    for i in 0..DIRECTORIES {
        std::fs::create_dir(dir.root.join(format!("d{i}"))).unwrap();
    }
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    for i in 0..DIRECTORIES {
        let path = dir.root.join(format!("d{i}"));
        if rename {
            std::fs::rename(&path, dir.root.join(format!("e{i}"))).unwrap();
        } else {
            std::fs::remove_dir(&path).unwrap();
        }
        std::fs::create_dir(&path).unwrap();
    }
    let first: Vec<PathBuf> = (0..DIRECTORIES).map(|i| dir.write(&format!("d{i}/a.ts"), "1")).collect();
    let first = missed(&mut source, first).await;
    let second: Vec<PathBuf> = (0..DIRECTORIES).map(|i| dir.write(&format!("d{i}/b.ts"), "2")).collect();
    let second = missed(&mut source, second).await;
    (first, second)
}

#[tokio::test]
async fn w1_a_directory_removed_and_made_again_is_watched() {
    let (first, second) = missed_files_of_directories_made_again(false).await;
    assert!(first.is_empty() && second.is_empty(), "missed first files {first:?}, second files {second:?}");
}

#[tokio::test]
async fn w2_a_directory_renamed_away_and_made_again_is_watched() {
    let (first, second) = missed_files_of_directories_made_again(true).await;
    assert!(first.is_empty() && second.is_empty(), "missed first files {first:?}, second files {second:?}");
}

/// The session takes `next` in a biased `select!`: a client event or a lazy request that comes first drops the future
/// of `next` (open question after Task 23). A dropped `next` must lose no batch. A thread writes files one at a time
/// and sends a tick after each write; the loop polls `next` first and drops it at each tick. Each file must still be
/// named.
#[tokio::test]
async fn a_cancelled_next_loses_no_change() {
    const FILES: usize = 200;
    let dir = Dir::new();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    let (tick, mut ticks) = tokio::sync::mpsc::unbounded_channel();
    let root = dir.root.clone();
    let writer = ferrobase_log::spawn_thread(move || {
        (0..FILES)
            .map(|i| {
                let path = root.join(format!("c{i}.ts"));
                std::fs::write(&path, "1").unwrap();
                tick.send(()).unwrap();
                path
            })
            .collect::<Vec<_>>()
    });
    let mut named: BTreeSet<PathBuf> = BTreeSet::new();
    let mut cancelled = 0usize;
    let mut ticks_open = true;
    let waited = tokio::time::timeout(HANG_GUARD, async {
        while named.len() < FILES {
            tokio::select! {
                biased;
                waiting = source.next() => {
                    for change in waiting.expect("the watcher ended").into_iter().flatten() {
                        if matches!(change.kind, ChangeKind::Create | ChangeKind::Update) {
                            named.insert(change.path);
                        }
                    }
                }
                tick = ticks.recv(), if ticks_open => match tick {
                    Some(()) => cancelled += 1,
                    None => ticks_open = false,
                },
            }
        }
    })
    .await;
    let files: BTreeSet<PathBuf> = writer.join().unwrap().into_iter().collect();
    let missed: Vec<&PathBuf> = files.difference(&named).collect();
    assert!(waited.is_ok() && missed.is_empty(), "hang guard: {} files never named, the first: {:?}", missed.len(), missed.first());
    assert!(cancelled > 0, "no tick dropped a pending next: the test did not cancel");
}

#[tokio::test]
async fn a_write_under_node_modules_gives_no_batch() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.root.join("node_modules/p")).unwrap();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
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
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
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
    let (mut source, _control) = WatcherSource::start(&roots, false).unwrap();
    dir.write("data/db.sqlite", "rows");
    dir.write("data/web/index.html", "<html></html>");
    let after = dir.write("after.txt", "after");
    let changes = batch_with(&mut source, &after).await;
    let data = dir.root.join("data");
    assert!(changes.iter().all(|change| !change.path.starts_with(&data)), "{changes:#?}");
}

/// Writes files below the native project directories of `dir` (`ios`, `android`, `.expo`), as a native debug build
/// does.
fn write_native_build(dir: &Dir) {
    for i in 0..50 {
        dir.write(&format!("ios/build/d{}/f{i}.o", i / 10), "o");
        dir.write(&format!("android/app/build/d{}/f{i}.class", i / 10), "c");
    }
    dir.write(".expo/devices.json", "{}");
}

/// Ruling 5 (G40): files that a native build writes below `<app>/ios`, `<app>/android` and `<app>/.expo` give no
/// batch: the next batch, which a write of `main.ts` gives, names only `main.ts`. A directory with such a name deeper
/// down is watched.
#[tokio::test]
async fn a_write_below_a_native_project_directory_gives_no_batch() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.root.join("ios")).unwrap();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    write_native_build(&dir);
    let main = dir.write("main.ts", "export {}\n");
    let changes = batch_with(&mut source, &main).await;
    assert_eq!(changes, [FileChange { path: main, kind: ChangeKind::Create }]);
    let nested = dir.write("src/ios/c.ts", "export {}\n");
    let changes = batch_with(&mut source, &nested).await;
    assert!(has(&changes, &nested, ChangeKind::Create), "{changes:#?}");
}

/// Ruling 5 (G40): the same for a root added while watching (a linked package).
#[tokio::test]
async fn a_write_below_a_native_project_directory_of_an_added_root_gives_no_batch() {
    let dir = Dir::new();
    let other = Dir::new();
    other.write("ios/Podfile", "platform :ios\n");
    let (mut source, control) = WatcherSource::start(&dir.roots(), false).unwrap();
    control.add_root(&other.root).unwrap();
    write_native_build(&other);
    other.write("ios/Podfile", "platform :ios, '15.1'\n");
    let main = other.write("main.ts", "export {}\n");
    let changes = batch_with(&mut source, &main).await;
    assert_eq!(changes, [FileChange { path: main, kind: ChangeKind::Create }]);
}

#[tokio::test]
async fn a_linked_directory_is_watched() {
    let dir = Dir::new();
    let other = Dir::new();
    let roots = WatchRoots { linked: vec![other.root.clone()], ..dir.roots() };
    let (mut source, _control) = WatcherSource::start(&roots, false).unwrap();
    let schema = other.write("schema.ts", "export const schema = 1\n");
    let changes = batch_with(&mut source, &schema).await;
    assert!(has(&changes, &schema, ChangeKind::Create), "{changes:#?}");
}

// Group 4 fixes: the cases of the review of Tasks 9 and 10.

/// A directory that is deleted gives one `Delete` of the directory only (on both systems). A file made later at the
/// path of one of its files is a new file: `Create`, as the Routes class of spec 7 needs for a new route file.
#[tokio::test]
async fn a_file_at_the_path_of_a_deleted_directory_is_created() {
    let dir = Dir::new();
    let x = dir.write("lib/x.ts", "1");
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::remove_dir_all(dir.root.join("lib")).unwrap();
    let lib = dir.root.join("lib");
    let changes = batch_with(&mut source, &lib).await;
    assert!(has(&changes, &lib, ChangeKind::Delete), "{changes:#?}");
    dir.write("lib/x.ts", "a new file");
    let changes = batch_with(&mut source, &x).await;
    assert_eq!(kinds(&changes, &x).first(), Some(&ChangeKind::Create), "{changes:#?}");
}

/// The same for a directory that is renamed: a new file at an old path is `Create`, and the moved file is `Create`
/// at its new path, then `Update` when it is written again.
#[tokio::test]
async fn a_file_at_the_old_path_of_a_renamed_directory_is_created() {
    let dir = Dir::new();
    let x = dir.write("lib/x.ts", "1");
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::rename(dir.root.join("lib"), dir.root.join("lib2")).unwrap();
    let moved = dir.root.join("lib2/x.ts");
    let changes = batch_with(&mut source, &moved).await;
    assert_eq!(kinds(&changes, &moved).first(), Some(&ChangeKind::Create), "{changes:#?}");
    dir.write("lib/x.ts", "a new file");
    let changes = batch_with(&mut source, &x).await;
    assert_eq!(kinds(&changes, &x).first(), Some(&ChangeKind::Create), "{changes:#?}");
    dir.write("lib2/x.ts", "the second text");
    let changes = batch_with(&mut source, &moved).await;
    assert!(kinds(&changes, &moved).iter().all(|kind| *kind == ChangeKind::Update), "{changes:#?}");
}

/// A directory that comes into the root from outside (a rename, as `git checkout` or an unpacked archive gives it) has
/// files that no watch saw made: the system gives one event, of the directory. Each of its files is a `Create`, and
/// a file below `node_modules` is not named.
#[tokio::test]
async fn the_files_of_a_directory_moved_into_the_root_are_created() {
    let dir = Dir::new();
    let outside = Dir::new();
    let x = outside.write("pkg/deep/x.ts", "1");
    let y = outside.write("pkg/y.ts", "2");
    outside.write("pkg/node_modules/m/index.js", "3");
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    std::fs::rename(outside.root.join("pkg"), dir.root.join("pkg")).unwrap();
    let (x, y) = (dir.root.join(x.strip_prefix(&outside.root).unwrap()), dir.root.join(y.strip_prefix(&outside.root).unwrap()));
    let changes = batch_with_all(&mut source, &[x.clone(), y.clone()]).await;
    assert_eq!(kinds(&changes, &x).first(), Some(&ChangeKind::Create), "{changes:#?}");
    assert_eq!(kinds(&changes, &y).first(), Some(&ChangeKind::Create), "{changes:#?}");
    assert!(!changes.iter().any(|change| change.path.components().any(|c| c.as_os_str() == "node_modules")), "{changes:#?}");
    std::fs::write(&x, "the second text").unwrap();
    let changes = batch_with(&mut source, &x).await;
    assert!(kinds(&changes, &x).iter().all(|kind| *kind == ChangeKind::Update), "{changes:#?}");
}

/// A file moved to another directory: a `Delete` of the old path and a `Create` of the new one.
#[tokio::test]
async fn a_rename_across_directories_is_a_delete_and_a_create() {
    let dir = Dir::new();
    let from = dir.write("a/x.ts", "1");
    std::fs::create_dir_all(dir.root.join("b")).unwrap();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    let to = dir.root.join("b/x.ts");
    std::fs::rename(&from, &to).unwrap();
    let changes = batch_with_all(&mut source, &[from.clone(), to.clone()]).await;
    assert!(kinds(&changes, &from).iter().all(|kind| *kind == ChangeKind::Delete), "{changes:#?}");
    assert_eq!(kinds(&changes, &to).first(), Some(&ChangeKind::Create), "{changes:#?}");
}

/// A new symbolic link is named; a write through it names the file that it points to.
#[tokio::test]
async fn a_symlink_is_named_and_a_write_through_it_names_its_target() {
    let dir = Dir::new();
    let target = dir.write("t.ts", "1");
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    let link = dir.root.join("link.ts");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let changes = batch_with(&mut source, &link).await;
    assert_eq!(kinds(&changes, &link).first(), Some(&ChangeKind::Create), "{changes:#?}");
    std::fs::write(&link, "through the link").unwrap();
    let changes = batch_with(&mut source, &target).await;
    assert!(has(&changes, &target, ChangeKind::Update), "{changes:#?}");
}

/// A file that is written in many small writes is named, first as `Create`, and never as `Delete`.
#[tokio::test]
async fn many_small_writes_of_a_new_file_name_it() {
    use std::io::Write as _;
    let dir = Dir::new();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    let path = dir.root.join("big.ts");
    let mut file = std::fs::File::create(&path).unwrap();
    for i in 0..2000 {
        writeln!(file, "export const v{i} = {i}").unwrap();
        file.flush().unwrap();
    }
    drop(file);
    let changes = batch_with(&mut source, &path).await;
    let found = kinds(&changes, &path);
    assert_eq!(found.first(), Some(&ChangeKind::Create), "{changes:#?}");
    assert!(!found.contains(&ChangeKind::Delete), "{changes:#?}");
}

/// A burst of saves (50 files, three times each) names each file, and none of them as `Create`.
#[tokio::test]
async fn a_burst_of_saves_names_each_file_as_an_update() {
    let dir = Dir::new();
    let files: Vec<PathBuf> = (0..50).map(|i| dir.write(&format!("s/f{i}.ts"), "0")).collect();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    for round in 0..3 {
        for (i, file) in files.iter().enumerate() {
            std::fs::write(file, format!("round {round} {i}")).unwrap();
        }
    }
    let changes = batch_with_all(&mut source, &files).await;
    assert!(changes.iter().all(|change| change.kind == ChangeKind::Update), "{changes:#?}");
}

#[tokio::test]
async fn a_write_under_git_gives_no_batch() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.root.join(".git/objects")).unwrap();
    let (mut source, _control) = WatcherSource::start(&dir.roots(), false).unwrap();
    dir.write(".git/index", "x");
    dir.write(".git/objects/ab", "x");
    dir.write("sub/.git/HEAD", "x");
    let after = dir.write("after.txt", "after");
    let changes = batch_with(&mut source, &after).await;
    assert!(changes.iter().all(|change| !change.path.components().any(|c| c.as_os_str() == ".git")), "{changes:#?}");
}

/// Q10 (B10, ruling 17): a root added to a running watcher gives events: a write of a file there is an `Update` (the
/// files that exist are known, so no `Create`), a new file is a `Create`. After `remove_root`, a write there gives no
/// batch: the next batch, which an event of the app gives, holds only the file of the app.
#[tokio::test]
async fn a_root_added_while_watching_gives_events() {
    let dir = Dir::new();
    let other = Dir::new();
    let known = other.write("known.ts", "one");
    let (mut source, control) = WatcherSource::start(&dir.roots(), false).unwrap();
    control.add_root(&other.root).unwrap();
    other.write("known.ts", "the second text");
    let changes = batch_with(&mut source, &known).await;
    assert_eq!(kinds(&changes, &known), [ChangeKind::Update], "{changes:#?}");
    let new = other.write("new.ts", "one");
    let changes = batch_with(&mut source, &new).await;
    assert!(has(&changes, &new, ChangeKind::Create), "{changes:#?}");
    control.remove_root(&other.root).unwrap();
    other.write("new.ts", "the second text");
    let app_file = dir.write("app.ts", "one");
    let changes = batch_with(&mut source, &app_file).await;
    assert_eq!(changes, [FileChange { path: app_file, kind: ChangeKind::Create }], "no change of the removed root");
    // The root can be added again: its files are known again, from the walk.
    control.add_root(&other.root).unwrap();
    other.write("new.ts", "the third text, which is longer");
    let changes = batch_with(&mut source, &new).await;
    assert_eq!(kinds(&changes, &new), [ChangeKind::Update], "{changes:#?}");
}

/// A linked directory that does not exist, or that is under `node_modules` (the library does not watch it, and says
/// nothing), is an error of `start`.
#[tokio::test]
async fn a_root_that_cannot_be_watched_is_an_error() {
    let dir = Dir::new();
    let other = Dir::new();
    let missing = WatchRoots { linked: vec![other.root.join("missing")], ..dir.roots() };
    let error = WatcherSource::start(&missing, false).err().expect("a missing linked directory is an error");
    assert!(error.to_string().contains("missing"), "{error}");
    let below = other.root.join("node_modules/pkg");
    std::fs::create_dir_all(&below).unwrap();
    let ignored = WatchRoots { linked: vec![below.clone()], ..dir.roots() };
    let error = WatcherSource::start(&ignored, false).err().expect("a linked directory under node_modules is an error");
    assert_eq!(error.to_string(), format!("the file watcher cannot watch {}", below.display()));
}

/// A root with mode 000: inotify cannot watch a directory that the process cannot read, so `start` fails on Linux.
/// FSEvents watches a path, not a directory that it opens, so `start` succeeds on macOS (spec 7).
///
/// The expected result comes from the process's own access to the directory, not from the user that the test thinks
/// it runs as: a process of root reads a directory of mode 000, so inotify watches it and `start` succeeds.
#[tokio::test]
async fn a_root_that_cannot_be_read_fails_on_linux_and_starts_on_macos() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = Dir::new();
    let other = Dir::new();
    let locked = other.root.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let roots = WatchRoots { linked: vec![locked.clone()], ..dir.roots() };
    let started = WatcherSource::start(&roots, false);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if cfg!(target_os = "macos") || readable {
        assert!(started.is_ok(), "{:?}", started.err());
    } else {
        let error = started.err().expect("inotify cannot watch a directory that it cannot read");
        assert_eq!(error.to_string(), format!("the file watcher cannot watch {}", locked.display()));
    }
}
