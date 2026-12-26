//! The file watcher of `ferrobase dev` (spec, section 7) as a change source: `rolldown_fs_watcher` (decision D5,
//! fact U10) on the app directory and on each linked package directory, with its debounce. Each batch of the library
//! is one batch of the source; the session merges the batches that wait (Task 15).
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    ops::Bound,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use anyhow::{Context, anyhow, bail};
use rolldown_common::WatcherChangeKind;
use rolldown_fs_watcher::{FsEvent, FsEventHandler, FsWatcher, FsWatcherConfig};
use rolldown_utils::pattern_filter::{StringOrRegex, normalize_path};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::change::{ChangeKind, ChangeSource, FileChange, Waiting};
use super::classify::CompanionRoot;

/// The directories that the watcher watches, and the directories below them that it does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchRoots {
    /// The app directory.
    pub app: PathBuf,
    /// The real directory of each package of `<app>/packages` that is a link to a place outside the app.
    pub linked: Vec<PathBuf>,
    /// The real directory of each Rust companion that is a link to a directory outside the app and outside
    /// `node_modules` (ruling 17), sorted. A companion in the store under `node_modules` changes only by an install.
    pub companions: Vec<PathBuf>,
    /// The real directory of each package of `<app>/packages` that is a link to a place inside the app, with the
    /// package name. The app root watches it already; the session gives its files the classes of a package.
    pub inside: Vec<(PathBuf, String)>,
    /// Directories below the roots that are not watched (the data directory when it is inside the app).
    pub ignored: Vec<PathBuf>,
}

impl WatchRoots {
    /// The roots of `app` (canonical): the real directory of each package of `<app>/packages` that is a link to a
    /// place outside the app (sorted), each package that is a link to a place inside the app (sorted), and `data` as
    /// ignored when it is inside the app.
    ///
    /// # Errors
    ///
    /// When `app` cannot be made canonical, `packages` cannot be read or has a directory with no valid package name,
    /// a linked package cannot be made canonical, or a package is a link to the app or to a directory that holds it.
    pub fn of(app: &Path, data: &Path) -> anyhow::Result<WatchRoots> {
        let app = app.canonicalize().with_context(|| format!("the app directory {}", app.display()))?;
        let mut linked = Vec::new();
        let mut inside = Vec::new();
        for package in crate::app::packages(&app)? {
            let is_link = std::fs::symlink_metadata(&package.dir).is_ok_and(|meta| meta.file_type().is_symlink());
            if !is_link {
                continue;
            }
            let real = package.dir.canonicalize().with_context(|| format!("the linked package {}", package.dir.display()))?;
            if app.starts_with(&real) {
                bail!(
                    "the package packages/{} is a link to {}, which holds the app; a package must be a directory of its own",
                    package.name,
                    real.display()
                );
            }
            if real.starts_with(&app) {
                inside.push((real, package.name.to_string()));
            } else {
                linked.push(real);
            }
        }
        linked.sort();
        linked.dedup();
        inside.sort();
        let data = canonical_or_given(data);
        let ignored = if data.starts_with(&app) && data != app { vec![data] } else { Vec::new() };
        Ok(WatchRoots { app, linked, companions: Vec::new(), inside, ignored })
    }

    /// As [`WatchRoots::of`], with the companions of the Rust packages of `client` that are watched roots.
    ///
    /// # Errors
    ///
    /// As [`WatchRoots::of`].
    pub fn of_set(app: &Path, data: &Path, client: &[ferrobase_build::ClientPackage]) -> anyhow::Result<WatchRoots> {
        let mut roots = WatchRoots::of(app, data)?;
        roots.companions = companion_roots(&roots.app, client).into_iter().filter(|c| !c.inside).map(|companion| companion.dir).collect();
        Ok(roots)
    }

    /// Each directory that the session holds a watch of: the linked packages and the companions, sorted.
    #[must_use]
    pub fn held(&self) -> BTreeSet<PathBuf> {
        self.linked.iter().chain(&self.companions).cloned().collect()
    }
}

/// The real directory of each installed companion of `client` that a person can edit: not below a `node_modules` (a store
/// changes only by an install, which changes `package.json` or the lockfile). One inside the app is listed with
/// `inside` (the app root has the watch, so it is no added root, but its files get the client rules). A companion that
/// cannot be made canonical is left out: the build says why.
pub(crate) fn companion_roots(app: &Path, client: &[ferrobase_build::ClientPackage]) -> Vec<CompanionRoot> {
    let mut roots: Vec<CompanionRoot> = client
        .iter()
        .filter(|package| package.companion_missing.is_none())
        .filter_map(|package| {
            let npm = package.companion.clone()?;
            let dir = package.dir.canonicalize().ok()?;
            let editable = !dir.components().any(|part| part.as_os_str() == "node_modules");
            let inside = dir.starts_with(app);
            editable.then(|| CompanionRoot { dir, link: package.dir.clone(), npm, package: package.name.clone(), inside })
        })
        .collect();
    roots.sort_by(|a, b| a.dir.cmp(&b.dir));
    roots.dedup_by(|a, b| a.dir == b.dir);
    roots
}

/// Adds and removes watched roots of a running [`WatcherSource`] (ruling 17). A per-instance handle; a test gives a
/// recording twin.
pub trait WatchControl: Send + Sync {
    /// Watches `dir` (canonical) and all below it; its files become known (no Create event for the files that exist).
    ///
    /// # Errors
    ///
    /// When the watcher cannot watch `dir`.
    fn add_root(&self, dir: &Path) -> anyhow::Result<()>;

    /// Stops the watch of `dir`; its known files are forgotten (no Delete event).
    ///
    /// # Errors
    ///
    /// When the watch cannot be stopped.
    fn remove_root(&self, dir: &Path) -> anyhow::Result<()>;
}

/// The debounce of the watcher, inside the change source (spec 7).
pub const DEBOUNCE_MS: u64 = 20;

/// The interval of the poll mode (the default of the library, and of chokidar).
const POLL_INTERVAL_MS: u64 = 100;

/// The file that marks a cache directory (<https://bford.info/cachedir/>).
const CACHEDIR_TAG: &str = "CACHEDIR.TAG";

/// The names of the directories that are never watched, wherever they are: the one list of the walks of an app.
/// `.ferrobase` holds the seed snapshots (plan 4d): `dev --seed` writes them during its own start.
const NEVER_WATCHED: [&str; 3] = ferrobase_build::walk::NEVER_WALKED;

/// The names of the directories directly below each root that are not watched (ruling 5 of the plan dev-fixes, G40):
/// the native projects (Xcode, Gradle and their build output) and the local state of the Expo CLI. Dev builds no
/// native code, and by convention no JS module of the app is there; a native debug build writes tens of thousands of
/// files there. A directory with one of these names deeper down is watched.
const NATIVE_PROJECTS: [&str; 3] = ["ios", "android", ".expo"];

/// The native project directories of `root` ([`NATIVE_PROJECTS`]).
fn native_dirs(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    NATIVE_PROJECTS.iter().map(move |name| root.join(name))
}

/// The directories that a walk below `roots` does not enter: `ignored` and the native project directories of each
/// root. The walk always enters the path that it starts at, so a root itself is always walked.
fn not_walked(roots: &[PathBuf], ignored: &[PathBuf]) -> Vec<PathBuf> {
    ignored.iter().cloned().chain(roots.iter().flat_map(|root| native_dirs(root))).collect()
}

/// The file watcher as a change source.
pub struct WatcherSource {
    /// The roots and their watchers stop when they are dropped, so the source keeps them (the control is the handle that
    /// the session gets, and a clone of this one).
    _roots: Arc<Roots>,
    /// The batches of the watcher, oldest first.
    batches: UnboundedReceiver<Vec<FileChange>>,
}

/// The roots that a running [`WatcherSource`] watches: one library watcher for each root, so that a root can be dropped.
/// Every watcher gives its events to one [`Handler`].
struct Roots {
    /// The app directory, canonical (the base of the patterns of each watcher).
    app: PathBuf,
    /// The directories below the roots that are not watched.
    ignored: Vec<PathBuf>,
    poll: bool,
    handler: Arc<Mutex<Handler>>,
    /// The library watcher of each root, by its canonical directory.
    watchers: Mutex<BTreeMap<PathBuf, FsWatcher>>,
}

/// The handler that each watcher of the roots gets: a lock around the one [`Handler`].
struct SharedHandler(Arc<Mutex<Handler>>);

impl FsEventHandler for SharedHandler {
    fn handle_rescan(&mut self, paths: Vec<PathBuf>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).handle_rescan(paths);
    }

    fn handle_events(&mut self, events: Vec<FsEvent>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).handle_events(events);
    }
}

impl Roots {
    /// Starts the library watcher of `dir` (canonical). The handler lock is held by the caller, so an event that comes
    /// before the caller made the files of `dir` known waits for it.
    fn watcher_of(&self, dir: &Path, tagged: &[PathBuf]) -> anyhow::Result<FsWatcher> {
        // A glob ignores a directory only when it matches every path below it, so each pattern ends with `/**`.
        let mut patterns: Vec<StringOrRegex> = NEVER_WATCHED.iter().map(|name| StringOrRegex::String(format!("**/{name}/**"))).collect();
        for skipped in self.ignored.iter().chain(tagged).cloned().chain(native_dirs(dir)) {
            patterns.push(StringOrRegex::String(format!("{}/**", glob_literal(&skipped))));
        }
        let config = FsWatcherConfig {
            enabled: true,
            use_debounce: true,
            debounce_delay: DEBOUNCE_MS,
            use_polling: self.poll,
            poll_interval: POLL_INTERVAL_MS,
            ignored: Some(patterns),
            cwd: self.app.clone(),
            ..FsWatcherConfig::default()
        };
        let mut watcher = FsWatcher::new(SharedHandler(self.handler.clone()), &config)
            .map_err(|error| anyhow!("the file watcher cannot start: {error:?}"))?;
        watcher.watch_paths([dir], |_| true).map_err(|error| anyhow!("the file watcher cannot watch {}: {error:?}", dir.display()))?;
        // The library skips a path that it cannot watch and tries it again at its next call; there is no next call.
        if !watcher.is_watched(dir) {
            bail!("the file watcher cannot watch {}", dir.display());
        }
        Ok(watcher)
    }
}

impl WatchControl for Roots {
    /// One library watcher for `dir`. The handler stays locked from the walk to the end, so an event of the new watcher
    /// waits until the files of `dir` are known (an event of a file that the walk found is then no `Create`).
    fn add_root(&self, dir: &Path) -> anyhow::Result<()> {
        let mut watchers = self.watchers.lock().unwrap_or_else(PoisonError::into_inner);
        if watchers.contains_key(dir) {
            return Ok(());
        }
        let mut handler = self.handler.lock().unwrap_or_else(PoisonError::into_inner);
        let mut roots = handler.roots.clone();
        roots.push(dir.to_path_buf());
        let found = walk(&[dir.to_path_buf()], &not_walked(&roots, &self.ignored));
        let watcher = self.watcher_of(dir, &found.tagged)?;
        handler.roots.push(dir.to_path_buf());
        handler.files.extend(stamped(found.files));
        watchers.insert(dir.to_path_buf(), watcher);
        Ok(())
    }

    /// Drops the watcher of `dir` and forgets its files. An event of the watcher that is already on its way names a path
    /// below no root any more, and the handler leaves it out.
    fn remove_root(&self, dir: &Path) -> anyhow::Result<()> {
        let watcher = self.watchers.lock().unwrap_or_else(PoisonError::into_inner).remove(dir);
        {
            let mut handler = self.handler.lock().unwrap_or_else(PoisonError::into_inner);
            handler.roots.retain(|root| root != dir);
            handler.files.remove_below(dir);
            handler.forget_tags_below(dir);
        }
        // Dropping the watcher stops its stream and joins the stream thread. The debouncer thread is only told to stop: it
        // can still call the handler once, and the root filter of the handler leaves that event out. The handler lock is
        // free here.
        drop(watcher);
        Ok(())
    }
}

impl WatcherSource {
    /// Watches `roots.app`, each `roots.linked` directory and each `roots.companions` directory with everything below.
    /// Not watched: at any depth, `node_modules`, `.git` and `.ferrobase`; directly below each root, `ios`, `android`
    /// and `.expo`; each directory of `roots.ignored`; and each directory that holds a `CACHEDIR.TAG`. The control that
    /// goes with the source adds and removes roots later (ruling 17).
    ///
    /// `poll` uses polling in place of the events of the operating system (for a file system that gives no events).
    ///
    /// # Errors
    ///
    /// When a root cannot be made canonical, or the watcher cannot start or cannot watch a root.
    pub fn start(roots: &WatchRoots, poll: bool) -> anyhow::Result<(WatcherSource, Arc<dyn WatchControl>)> {
        let app = roots.app.canonicalize().with_context(|| format!("the app directory {}", roots.app.display()))?;
        let ignored: Vec<PathBuf> = roots.ignored.iter().map(|dir| canonical_or_given(dir)).collect();
        let found = walk(std::slice::from_ref(&app), &not_walked(std::slice::from_ref(&app), &ignored));
        let (sender, batches) = unbounded_channel();
        let handler = Arc::new(Mutex::new(Handler::with_found(vec![app.clone()], ignored.clone(), sender, found.files)));
        let shared = Arc::new(Roots { app: app.clone(), ignored, poll, handler, watchers: Mutex::new(BTreeMap::new()) });
        let watcher = shared.watcher_of(&app, &found.tagged)?;
        shared.watchers.lock().unwrap_or_else(PoisonError::into_inner).insert(app, watcher);
        for linked in &roots.linked {
            let dir = linked.canonicalize().with_context(|| format!("the linked directory {}", linked.display()))?;
            shared.add_root(&dir)?;
        }
        for companion in &roots.companions {
            let dir = companion.canonicalize().with_context(|| format!("the companion directory {}", companion.display()))?;
            shared.add_root(&dir)?;
        }
        let control: Arc<dyn WatchControl> = shared.clone();
        Ok((WatcherSource { _roots: shared, batches }, control))
    }
}

impl ChangeSource for WatcherSource {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>> {
        Box::pin(async move {
            let mut waiting = vec![self.batches.recv().await?];
            while let Ok(batch) = self.batches.try_recv() {
                waiting.push(batch);
            }
            Some(waiting)
        })
    }
}

/// What the handler keeps of a file to see a change that no event named (a rescan): its size, its time, and on Unix
/// its identity (device and inode: another file renamed onto the path) and the time of the last change of its
/// metadata (`ctime`: a write whose time was put back; no call can set it).
///
/// A file system keeps these times with a coarse clock (a tick of some milliseconds on Linux, one second or two on
/// some file systems). A write in the same tick as the stamp, of the same size, with its time put back, changes no
/// field. So a file whose last change is less than [`RACY_WINDOW`] older than its stamp also keeps the hash of its
/// bytes, and a rescan compares them (git's "racily clean" rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Device, inode, and `ctime` in seconds and nanoseconds.
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    /// The SHA-256 of the bytes, for a file whose last change was in the window of the stamp.
    content: Option<[u8; 32]>,
}

/// The coarsest clock of a common file system (FAT: two seconds).
const RACY_WINDOW: Duration = Duration::from_secs(2);

/// The stamp of `path` now; `None` when it cannot be read (it is then compared as such).
fn stamp(path: &Path) -> Option<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let taken = SystemTime::now();
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let changed = u64::try_from(meta.ctime())
        .ok()
        .and_then(|secs| SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, u32::try_from(meta.ctime_nsec()).unwrap_or(0))));
    #[cfg(not(unix))]
    let changed = meta.modified().ok();
    // A time that cannot be read, or a change in the window (or after the stamp: a clock step), keeps the bytes.
    let racy = changed.is_none_or(|changed| taken.duration_since(changed).map_or(true, |age| age < RACY_WINDOW));
    Some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        content: if racy { content_hash(path) } else { None },
    })
}

/// The SHA-256 of the bytes of `path`; `None` when it cannot be read.
fn content_hash(path: &Path) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    std::fs::read(path).ok().map(|bytes| Sha256::digest(bytes).into())
}

/// Whether the file `path`, known with the stamp `known`, changed: a field of its stamp `now` differs, or the hash of
/// its bytes, which `known` keeps when its last change was in the window of its stamp.
fn changed(path: &Path, known: Option<&Stamp>, now: Option<&Stamp>) -> bool {
    let (Some(known), Some(now)) = (known, now) else { return known.is_some() != now.is_some() };
    let fields = |stamp: &Stamp| Stamp { content: None, ..*stamp };
    if fields(known) != fields(now) {
        return true;
    }
    match known.content {
        Some(hash) => now.content.or_else(|| content_hash(path)) != Some(hash),
        None => false,
    }
}

/// Gives the events of the watcher to the source, with no change below a directory that holds a `CACHEDIR.TAG`.
struct Handler {
    /// The watched roots, canonical.
    roots: Vec<PathBuf>,
    /// The directories below the roots that are not watched (`WatchRoots::ignored`), for a rescan. The native project
    /// directories of each root are not walked either ([`not_walked`]); they go with the root.
    ignored: Vec<PathBuf>,
    sender: UnboundedSender<Vec<FileChange>>,
    /// For each directory that an event was below: whether it holds a `CACHEDIR.TAG`. Ordered, so that the directories
    /// below a path are one range.
    tagged: BTreeMap<PathBuf, bool>,
    /// The watched files that exist, as the walk at the start and the events since give them, each with its stamp.
    files: KnownFiles,
    /// Each directory of `tagged` that a lookup below a path reads adds one (a test counts the work with it).
    visits: Visits,
}

/// A count of work for a test. Only a test build keeps the number.
#[derive(Default)]
struct Visits(#[cfg(test)] usize);

impl Visits {
    fn add(&mut self, count: usize) {
        #[cfg(test)]
        {
            self.0 = self.0.saturating_add(count);
        }
        #[cfg(not(test))]
        let _ = count;
    }
}

/// The keys of `map` at `dir` and below it. `Path` sorts by component, so they are one range from `dir`; the first key
/// that is not below `dir` ends it. Each key that the range reads adds one to `visits`.
fn keys_below<V>(map: &BTreeMap<PathBuf, V>, dir: &Path, visits: &mut Visits) -> Vec<PathBuf> {
    map.range::<Path, _>((Bound::Included(dir), Bound::Unbounded))
        .map(|(path, _)| path)
        .inspect(|_| visits.add(1))
        .take_while(|path| path.starts_with(dir))
        .cloned()
        .collect()
}

/// The known files of the handler, in a module of their own: only the methods of [`known::KnownFiles`] change its
/// fields, so the index stays in step with the files.
mod known {
    use std::collections::BTreeMap;
    #[cfg(unix)]
    use std::collections::{BTreeSet, HashMap};
    use std::path::{Path, PathBuf};

    #[cfg(unix)]
    use super::inode_of;
    use super::{Stamp, Visits, keys_below};

    /// The files that the handler knows, each with its stamp, and an index from device and inode to the known paths
    /// that have it (the old side of a rename, `Handler::moved_away`). Each change goes through this type, so the index
    /// and the files stay in step.
    #[derive(Default)]
    pub(super) struct KnownFiles {
        /// Ordered, so that the files below a directory are one range.
        files: BTreeMap<PathBuf, Option<Stamp>>,
        /// The known paths of each device and inode. A file with no stamp has no entry; an empty set is removed.
        #[cfg(unix)]
        by_inode: HashMap<(u64, u64), BTreeSet<PathBuf>>,
        /// Each path that a lookup below a directory or by inode reads adds one (a test counts the work with it).
        visits: Visits,
    }

    impl KnownFiles {
        pub(super) fn get(&self, path: &Path) -> Option<&Option<Stamp>> {
            self.files.get(path)
        }

        pub(super) fn contains(&self, path: &Path) -> bool {
            self.files.contains_key(path)
        }

        /// Each known path, sorted.
        #[cfg(test)]
        pub(super) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
            self.files.keys()
        }

        /// The count of the paths that the lookups read.
        #[cfg(test)]
        pub(super) fn visits(&self) -> usize {
            self.visits.0
        }

        /// Puts `path` with `stamp`; gives the stamp that it had, when it was known.
        pub(super) fn insert(&mut self, path: PathBuf, stamp: Option<Stamp>) -> Option<Option<Stamp>> {
            #[cfg(unix)]
            if let Some(stamp) = stamp {
                self.by_inode.entry(inode_of(&stamp)).or_default().insert(path.clone());
            }
            let old = self.files.insert(path.clone(), stamp);
            #[cfg(unix)]
            if let Some(Some(old)) = old
                && stamp.is_none_or(|stamp| inode_of(&stamp) != inode_of(&old))
            {
                self.unindex(&path, &old);
            }
            old
        }

        pub(super) fn extend(&mut self, files: impl IntoIterator<Item = (PathBuf, Option<Stamp>)>) {
            for (path, stamp) in files {
                self.insert(path, stamp);
            }
        }

        pub(super) fn remove(&mut self, path: &Path) -> Option<Option<Stamp>> {
            let old = self.files.remove(path);
            #[cfg(unix)]
            if let Some(Some(old)) = old {
                self.unindex(path, &old);
            }
            old
        }

        /// Removes `path` from the index entry of the stamp `old`.
        #[cfg(unix)]
        fn unindex(&mut self, path: &Path, old: &Stamp) {
            let inode = inode_of(old);
            if let Some(paths) = self.by_inode.get_mut(&inode) {
                paths.remove(path);
                if paths.is_empty() {
                    self.by_inode.remove(&inode);
                }
            }
        }

        /// The known paths at `dir` and below it.
        pub(super) fn below(&mut self, dir: &Path) -> Vec<PathBuf> {
            keys_below(&self.files, dir, &mut self.visits)
        }

        /// Forgets the known paths at `dir` and below it.
        pub(super) fn remove_below(&mut self, dir: &Path) {
            for path in self.below(dir) {
                self.remove(&path);
            }
        }

        /// The known paths whose stamp has the device and inode `inode`.
        #[cfg(unix)]
        pub(super) fn with_inode(&mut self, inode: (u64, u64)) -> Vec<PathBuf> {
            let paths: Vec<PathBuf> = self.by_inode.get(&inode).map_or_default(|paths| paths.iter().cloned().collect());
            self.visits.add(paths.len());
            paths
        }
    }
}

use known::KnownFiles;

/// The device and inode of `stamp`.
#[cfg(unix)]
fn inode_of(stamp: &Stamp) -> (u64, u64) {
    (stamp.identity.0, stamp.identity.1)
}

impl FsEventHandler for Handler {
    /// The backend lost events (FSEvents in a burst; the patch of `rolldown_fs_watcher`): no event names what changed.
    /// The roots are walked again and compared with the known files: a new file is a `Create`, a file that is gone a
    /// `Delete`, a file whose stamp changed an `Update`. One batch, sorted by path. Below a path that the walk could not
    /// read, nothing is known now: the known files there stay as they are, with no `Delete`.
    fn handle_rescan(&mut self, _paths: Vec<PathBuf>) {
        self.rescan(|| {});
    }

    fn handle_events(&mut self, events: Vec<FsEvent>) {
        self.events(events);
    }
}

impl Handler {
    /// The body of `handle_rescan`; `after_walk` runs between the walk and the stamps (a test removes a file there).
    fn rescan(&mut self, after_walk: impl FnOnce()) {
        let roots = self.roots.clone();
        let batch = self.differences(&roots, after_walk);
        // The answers about tags are made again from the disk.
        self.tagged.clear();
        if !batch.is_empty() {
            // The send fails only when the source was dropped: then no one waits for the batch.
            let _ = self.sender.send(batch);
        }
    }

    /// Walks `tops` (each a root, or a path below a root) and compares what it finds with the known files below them:
    /// a new file is a `Create`, a file that is gone a `Delete`, a file whose stamp changed an `Update`. The known files
    /// below `tops` become those that the walk found. Below a path that the walk could not read, nothing is known now:
    /// the known files there stay, with no `Delete`. Sorted by path. `after_walk` runs between the walk and the stamps
    /// (a test removes a file there).
    fn differences(&mut self, tops: &[PathBuf], after_walk: impl FnOnce()) -> Vec<FileChange> {
        let found = walk(tops, &not_walked(&self.roots, &self.ignored));
        after_walk();
        let mut now = stamped(found.files);
        // Two tops can overlap (a root inside another root): the set holds each path once.
        let below: BTreeSet<PathBuf> = tops.iter().flat_map(|top| self.files.below(top)).collect();
        for path in &below {
            if found.failed.iter().any(|failed| path.starts_with(failed)) {
                now.entry(path.clone()).or_insert(self.files.get(path).copied().flatten());
            }
        }
        let mut batch: Vec<FileChange> = Vec::new();
        for (path, now_stamp) in &now {
            match self.files.get(path) {
                None => batch.push(FileChange { path: path.clone(), kind: ChangeKind::Create }),
                Some(known) if changed(path, known.as_ref(), now_stamp.as_ref()) => {
                    batch.push(FileChange { path: path.clone(), kind: ChangeKind::Update });
                }
                Some(_) => {}
            }
        }
        batch.extend(
            below.iter().filter(|path| !now.contains_key(*path)).map(|path| FileChange { path: path.clone(), kind: ChangeKind::Delete }),
        );
        batch.sort_by(|a, b| a.path.cmp(&b.path));
        for path in below {
            self.files.remove(&path);
        }
        self.files.extend(now);
        batch
    }

    /// The body of `handle_events`.
    fn events(&mut self, events: Vec<FsEvent>) {
        // A tag that comes or goes changes the answer for its directory. The patterns of the watcher hold only the
        // tagged directories of the start; a later tag is found here.
        for event in &events {
            if event.path.file_name().is_some_and(|name| name == CACHEDIR_TAG)
                && let Some(dir) = event.path.parent()
            {
                self.tagged.remove(dir);
            }
        }
        let mut batch: Vec<FileChange> = Vec::with_capacity(events.len());
        for event in events {
            // A root that was removed (`WatchControl::remove_root`) can still have events on their way.
            if !self.roots.iter().any(|root| event.path.starts_with(root)) || self.is_below_a_tag(&event.path) {
                continue;
            }
            // The removal of a path that exists again (review of Task 24, a ruling): the patch of `rolldown-notify` gives
            // `Remove`, then `Create`, and the debouncer can flush them in two batches. A `Delete` would make the session
            // delete files that exist; the differences below the path are what changed.
            if matches!(event.kind, WatcherChangeKind::Delete)
                && std::fs::symlink_metadata(&event.path).is_ok()
                && !event.path.join(CACHEDIR_TAG).is_file()
            {
                batch.extend(self.differences(std::slice::from_ref(&event.path), || {}));
                continue;
            }
            // FSEvents can give the events of writes that ended before the stream started (Task 26): a known file whose
            // stamp did not change is no change.
            if matches!(event.kind, WatcherChangeKind::Create | WatcherChangeKind::Update)
                && let Some(known) = self.files.get(&event.path)
                && !changed(&event.path, known.as_ref(), stamp(&event.path).as_ref())
            {
                continue;
            }
            if matches!(event.kind, WatcherChangeKind::Create | WatcherChangeKind::Update) && !self.files.contains(&event.path) {
                batch.extend(self.moved_away(&event.path).into_iter().map(|path| FileChange { path, kind: ChangeKind::Delete }));
            }
            batch.push(FileChange { kind: self.kind(&event), path: event.path });
        }
        if !batch.is_empty() {
            // The send fails only when the source was dropped: then no one waits for the batch.
            let _ = self.sender.send(batch);
        }
    }
}

/// Each of `files` with its stamp now.
///
/// A file that is gone since the walk (no entry at its path at all) is not in the result, so that a rescan gives its
/// `Delete`. A file whose stamp cannot be read for another reason (a link to nothing, no access) keeps `None`.
fn stamped(files: BTreeSet<PathBuf>) -> BTreeMap<PathBuf, Option<Stamp>> {
    files
        .into_iter()
        .filter_map(|file| match stamp(&file) {
            Some(now) => Some((file, Some(now))),
            None if std::fs::symlink_metadata(&file).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) => None,
            None => Some((file, None)),
        })
        .collect()
}

impl Handler {
    /// A handler for `roots` (canonical) without `ignored`, which knows the files that a walk finds now.
    #[cfg(test)]
    fn new(roots: Vec<PathBuf>, ignored: Vec<PathBuf>, sender: UnboundedSender<Vec<FileChange>>) -> Self {
        let found = walk(&roots, &not_walked(&roots, &ignored));
        Self::with_found(roots, ignored, sender, found.files)
    }

    /// A handler that knows `files` (the walk at the start).
    fn with_found(roots: Vec<PathBuf>, ignored: Vec<PathBuf>, sender: UnboundedSender<Vec<FileChange>>, files: BTreeSet<PathBuf>) -> Self {
        let mut known = KnownFiles::default();
        known.extend(stamped(files));
        Self { roots, ignored, sender, tagged: BTreeMap::new(), files: known, visits: Visits::default() }
    }

    /// Forgets the answers about tags at `dir` and below it.
    fn forget_tags_below(&mut self, dir: &Path) {
        for tagged in keys_below(&self.tagged, dir, &mut self.visits) {
            self.tagged.remove(&tagged);
        }
    }

    /// Whether a directory between `path` and its root (the root not included) holds a `CACHEDIR.TAG`.
    fn is_below_a_tag(&mut self, path: &Path) -> bool {
        let Some(root) = self.roots.iter().filter(|root| path.starts_with(root)).max_by_key(|root| root.as_os_str().len()) else {
            return false;
        };
        for dir in path.ancestors().skip(1).take_while(|dir| *dir != root.as_path() && dir.starts_with(root)) {
            let tagged = *self.tagged.entry(dir.to_path_buf()).or_insert_with(|| dir.join(CACHEDIR_TAG).is_file());
            if tagged {
                return true;
            }
        }
        false
    }
}

impl Handler {
    /// The known files that are gone and had the device and inode of the file at `path` now: the old side of a rename
    /// that no event named. FSEvents repeats the flag "created" of a file that was written just before the stream
    /// started; the debouncer then takes a rename of that file as a new file, moves its `Create` to the new path and
    /// gives no event of the old one. The files leave the handler, as for a `Delete`. Only a file that the handler does
    /// not know asks; the index of the device and inode gives the candidates, so a new file reads no other known file.
    #[cfg(unix)]
    fn moved_away(&mut self, path: &Path) -> Vec<PathBuf> {
        let Some(now) = stamp(path) else { return Vec::new() };
        let gone: Vec<PathBuf> = self
            .files
            .with_inode(inode_of(&now))
            .into_iter()
            .filter(|file| std::fs::symlink_metadata(file).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
            .collect();
        for file in &gone {
            self.files.remove(file);
        }
        gone
    }

    /// No identity of a file to compare: the old side of such a rename stays until a rescan.
    #[cfg(not(unix))]
    fn moved_away(&mut self, _path: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The kind of the change that `event` is. The library says `Create` for each event of a file that exists and
    /// whose event has the flag "created": FSEvents keeps the flags of a path from earlier events, so on macOS a write
    /// of a file that was created while the watcher ran is `Create` again (and so is a rename over a file). A `Create`
    /// of a file that exists before the event is an `Update`: the classes of the session (spec 7) give a full build for
    /// a new route file, not for a saved one. The other way too: when FSEvents dropped or coalesced the event with
    /// "created", the first event of a new file says only "modified"; an `Update` of a file that the handler does not
    /// know is a `Create`.
    fn kind(&mut self, event: &FsEvent) -> ChangeKind {
        match event.kind {
            WatcherChangeKind::Create | WatcherChangeKind::Update => {
                let known = self.files.insert(event.path.clone(), stamp(&event.path)).is_some();
                if known { ChangeKind::Update } else { ChangeKind::Create }
            }
            WatcherChangeKind::Delete => {
                // A directory that goes (a delete or a rename) gives one `Delete` of the directory only, on both
                // systems: every file below it goes with it, so that a new file at one of their paths is a `Create`.
                self.files.remove_below(&event.path);
                // A directory made again at the same path has no tag until one is written.
                self.forget_tags_below(&event.path);
                ChangeKind::Delete
            }
        }
    }
}

/// What the watched roots hold when the watcher starts.
struct Found {
    /// The directories below the roots that hold a `CACHEDIR.TAG`.
    tagged: Vec<PathBuf>,
    /// The files that are watched.
    files: BTreeSet<PathBuf>,
    /// The paths that the walk could not read (a directory with no read access, a file that went during the walk):
    /// what is below them is not known.
    failed: Vec<PathBuf>,
}

/// Walks `roots`. The walk does not enter a directory that is never watched or that `ignored` holds ([`not_walked`]).
fn walk(roots: &[PathBuf], ignored: &[PathBuf]) -> Found {
    let mut tagged = Vec::new();
    let mut files = BTreeSet::new();
    let mut failed = Vec::new();
    for root in roots {
        // A root that is a link is not followed (review of Task 25): the walk of a path that an event names (a link made
        // again) must not know files through it. The roots of the start and of a rescan are canonical: no link.
        let walk = walkdir::WalkDir::new(root).follow_root_links(false).into_iter().filter_entry(|entry| {
            entry.depth() == 0
                || !(entry.file_type().is_dir()
                    && (NEVER_WATCHED.iter().any(|name| entry.file_name() == *name) || ignored.iter().any(|dir| dir == entry.path())))
        });
        // A directory that cannot be read cannot be watched either; the walk goes on, and keeps its path.
        let entries =
            walk.filter_map(|entry| entry.map_err(|error| failed.push(error.path().map_or_else(|| root.clone(), Path::to_path_buf))).ok());
        for entry in entries {
            if entry.file_type().is_dir() {
                continue;
            }
            if entry.depth() > 1
                && entry.file_name() == CACHEDIR_TAG
                && let Some(dir) = entry.path().parent()
            {
                tagged.push(dir.to_path_buf());
            }
            files.insert(entry.into_path());
        }
    }
    files.retain(|file| !tagged.iter().any(|dir| file.starts_with(dir)));
    Found { tagged, files, failed }
}

/// The canonical form of `dir`; for a directory that does not exist yet, its canonical parent joined with its name;
/// else `dir` as it is.
fn canonical_or_given(dir: &Path) -> PathBuf {
    if let Ok(canonical) = dir.canonicalize() {
        return canonical;
    }
    match (dir.parent().map(Path::canonicalize), dir.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => dir.to_path_buf(),
    }
}

/// `path` as a glob that matches only itself: the separators as `/`, and each character of the glob syntax escaped.
fn glob_literal(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut glob = String::with_capacity(text.len() + 8);
    for c in normalize_path(&text).chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']' | '{' | '}' | '!') {
            glob.push('\\');
        }
        glob.push(c);
    }
    glob
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glob_literal_escapes_the_glob_syntax() {
        assert_eq!(glob_literal(Path::new("/a/[b]/c*{d}!")), "/a/\\[b\\]/c\\*\\{d\\}\\!");
    }

    /// The rescan path (the patch of `rolldown_fs_watcher`): the backend lost events (FSEvents in a burst) and says so
    /// with one rescan. The handler walks the roots and gives each difference with the files that it knows: a new file
    /// is a `Create`, a file that is gone a `Delete`, a file whose size or time changed an `Update`. Nothing below
    /// `node_modules`, an ignored directory or a tagged directory. A second rescan with no change gives no batch.
    #[test]
    fn a_rescan_gives_each_difference_with_the_known_files() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let a = write("a.ts", "1");
        let b = write("lib/b.ts", "1");
        write("cache/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55");
        write("data/d.db", "1");
        let (sender, mut batches) = unbounded_channel();
        let mut handler = Handler::new(vec![root.clone()], vec![root.join("data")], sender);
        // Changes that no event named.
        write("a.ts", "a longer text");
        std::fs::remove_file(&b).unwrap();
        let c = write("new/c.ts", "1");
        write("node_modules/m/index.js", "1");
        write("cache/x", "1");
        write("data/e.db", "1");
        handler.handle_rescan(vec![root.clone()]);
        let mut batch = batches.try_recv().expect("a rescan with differences gives one batch");
        batch.sort_by(|x, y| x.path.cmp(&y.path));
        assert_eq!(
            batch,
            vec![
                FileChange { path: a, kind: ChangeKind::Update },
                FileChange { path: b, kind: ChangeKind::Delete },
                FileChange { path: c, kind: ChangeKind::Create },
            ]
        );
        handler.handle_rescan(vec![root]);
        assert!(batches.try_recv().is_err(), "no change since the last rescan: no batch");
    }

    #[test]
    fn the_roots_have_each_linked_package_and_ignore_the_data_directory_inside_the_app() {
        let dir = ferrobase_testlog::private_tempdir();
        let base = dir.path().canonicalize().unwrap();
        let app = base.join("app");
        std::fs::create_dir_all(app.join("packages/todo")).unwrap();
        std::fs::create_dir_all(base.join("notes")).unwrap();
        std::os::unix::fs::symlink(base.join("notes"), app.join("packages/notes")).unwrap();
        let roots = WatchRoots::of(&app, &app.join(".data")).unwrap();
        let expected = WatchRoots {
            app: app.clone(),
            linked: vec![base.join("notes")],
            companions: Vec::new(),
            inside: Vec::new(),
            ignored: vec![app.join(".data")],
        };
        assert_eq!(roots, expected);
        // A data directory outside the app is no part of the roots; a relative app is made canonical.
        let roots = WatchRoots::of(&app.join("packages/.."), &base.join("data")).unwrap();
        assert_eq!(roots, WatchRoots { ignored: Vec::new(), ..expected });
        // A package that links to a place inside the app is watched with the app, and the session knows it as a
        // package (review of Task 17).
        std::fs::create_dir_all(app.join("lib/shared")).unwrap();
        std::os::unix::fs::symlink(app.join("lib/shared"), app.join("packages/shared")).unwrap();
        let roots = WatchRoots::of(&app, &base.join("data")).unwrap();
        assert_eq!(roots.linked, vec![base.join("notes")]);
        assert_eq!(roots.inside, vec![(app.join("lib/shared"), "shared".to_string())]);
    }

    /// The client package `name`, whose files are in `dir`; a companion when `npm` is given.
    fn client_package(name: &str, dir: PathBuf, npm: Option<&str>, missing: bool) -> ferrobase_build::ClientPackage {
        ferrobase_build::ClientPackage {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            dir,
            companion: npm.map(str::to_string),
            companion_missing: (missing && npm.is_some()).then(|| npm.unwrap_or_default().to_string()),
            routes: Some("routes".to_string()),
            public_routes: None,
            nav: None,
            settings: Vec::new(),
            help: None,
            native_modules: Vec::new(),
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        }
    }

    /// Ruling 17: a companion is a watched root when it is a link to a directory outside the app and outside
    /// `node_modules`. A companion in a store below `node_modules`, one inside the app, one that is not installed and a JS
    /// package are not.
    #[test]
    fn a_companion_is_a_root_only_when_a_person_can_edit_it() {
        let dir = ferrobase_testlog::private_tempdir();
        let base = dir.path().canonicalize().unwrap();
        let app = base.join("app");
        let (developed, store, inside) = (base.join("fbclient-client"), app.join("node_modules/.pnpm/x/node_modules/y"), app.join("lib/y"));
        for place in [&developed, &store, &inside, &app.join("node_modules/@acme")] {
            std::fs::create_dir_all(place).unwrap();
        }
        let link = |name: &str, target: &Path| {
            let link = app.join("node_modules/@acme").join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            link
        };
        let client = [
            client_package("developed", link("developed", &developed), Some("@acme/developed"), false),
            client_package("stored", link("stored", &store), Some("@acme/stored"), false),
            client_package("inside", link("inside", &inside), Some("@acme/inside"), false),
            client_package("missing", app.join("node_modules/@acme/missing"), Some("@acme/missing"), true),
            client_package("js", app.join("packages/js"), None, false),
        ];
        let roots = companion_roots(&app, &client);
        // Sorted by directory: the one inside the app has the app's client rules but is no added root.
        assert_eq!(roots.len(), 2, "{roots:?}");
        let (inside_root, developed_root) = if roots[0].inside { (&roots[0], &roots[1]) } else { (&roots[1], &roots[0]) };
        assert_eq!((inside_root.package.as_str(), inside_root.inside), ("inside", true));
        assert_eq!(
            (developed_root.dir.clone(), developed_root.npm.as_str(), developed_root.package.as_str(), developed_root.inside),
            (developed.clone(), "@acme/developed", "developed", false)
        );
        assert_eq!(developed_root.link, app.join("node_modules/@acme/developed"));
        std::fs::create_dir_all(app.join("packages")).unwrap();
        let set = WatchRoots::of_set(&app, &base.join("data"), &client).unwrap();
        assert_eq!(set.held(), BTreeSet::from([developed.clone()]));
        assert_eq!(set.companions, std::slice::from_ref(&developed));
    }

    /// A package that links to the app or to a directory that holds it would watch the app again below itself; it is
    /// refused (review of Task 17).
    #[test]
    fn a_package_that_links_to_a_directory_that_holds_the_app_is_refused() {
        let dir = ferrobase_testlog::private_tempdir();
        let base = dir.path().canonicalize().unwrap();
        let app = base.join("app");
        std::fs::create_dir_all(app.join("packages")).unwrap();
        std::os::unix::fs::symlink(&base, app.join("packages/up")).unwrap();
        let error = format!("{:#}", WatchRoots::of(&app, &base.join("data")).unwrap_err());
        assert!(error.contains("packages/up") && error.contains("holds the app"), "{error}");
        std::fs::remove_file(app.join("packages/up")).unwrap();
        std::os::unix::fs::symlink(&app, app.join("packages/up")).unwrap();
        let error = format!("{:#}", WatchRoots::of(&app, &base.join("data")).unwrap_err());
        assert!(error.contains("packages/up") && error.contains("holds the app"), "{error}");
    }

    /// A temporary root with the file `a.ts` (and `lib/b.ts` when `lib`), and a handler that knows them.
    fn root_with_a(lib: bool) -> (tempfile::TempDir, PathBuf, Handler, UnboundedReceiver<Vec<FileChange>>) {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.ts"), "1").unwrap();
        if lib {
            std::fs::create_dir(root.join("lib")).unwrap();
            std::fs::write(root.join("lib/b.ts"), "1").unwrap();
        }
        let (sender, batches) = unbounded_channel();
        let handler = Handler::new(vec![root.clone()], Vec::new(), sender);
        (dir, root, handler, batches)
    }

    /// Review of Task 13: a write that keeps the size, with the time of the file put back (a tool that keeps the
    /// time, a clock step), is still an `Update` at a rescan: the stamp has the time of the last change of the file's
    /// metadata, which no one can put back.
    #[test]
    fn a_rescan_sees_a_write_of_the_same_size_with_the_old_time() {
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        let a = root.join("a.ts");
        let modified = std::fs::metadata(&a).unwrap().modified().unwrap();
        std::fs::write(&a, "2").unwrap();
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(modified).unwrap();
        assert_eq!(std::fs::metadata(&a).unwrap().modified().unwrap(), modified, "the test put the time back");
        handler.handle_rescan(vec![root]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: a, kind: ChangeKind::Update }]));
    }

    /// A rename whose old side no event names: FSEvents repeats the flag "created" of a file that was written just
    /// before the stream started, so the debouncer takes the file as new and moves its `Create` to the new path, with no
    /// event of the old one (CI on macOS, `a_rename_across_directories_is_a_delete_and_a_create`). The `Create` of a
    /// path with the device and inode of a known file that is gone also gives the `Delete` of that file. The twin: a
    /// new file with an inode of its own gives its `Create` only.
    #[cfg(unix)]
    #[test]
    fn a_create_with_the_inode_of_a_known_file_that_is_gone_deletes_it() {
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        let a = root.join("a.ts");
        let b = root.join("b.ts");
        std::fs::rename(&a, &b).unwrap();
        handler.handle_events(vec![FsEvent::new(b.clone(), WatcherChangeKind::Create)]);
        assert_eq!(
            batches.try_recv().ok(),
            Some(vec![FileChange { path: a, kind: ChangeKind::Delete }, FileChange { path: b, kind: ChangeKind::Create }])
        );
        let c = root.join("c.ts");
        std::fs::write(&c, "1").unwrap();
        handler.handle_events(vec![FsEvent::new(c.clone(), WatcherChangeKind::Create)]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: c, kind: ChangeKind::Create }]));
    }

    /// Review of Task 13: another file renamed onto a known path, with the same size and time, is an `Update` at a
    /// rescan: the stamp has the identity of the file.
    #[test]
    fn a_rescan_sees_a_rename_onto_a_known_path() {
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        let a = root.join("a.ts");
        let modified = std::fs::metadata(&a).unwrap().modified().unwrap();
        let other = root.join("a.ts.tmp");
        std::fs::write(&other, "1").unwrap();
        std::fs::File::options().write(true).open(&other).unwrap().set_modified(modified).unwrap();
        std::fs::rename(&other, &a).unwrap();
        handler.handle_rescan(vec![root]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: a, kind: ChangeKind::Update }]));
    }

    /// Review of Task 13: a directory that the walk of a rescan cannot read gives no `Delete` for the files below it,
    /// which still exist; when it can be read again, a change below it is seen.
    #[cfg(unix)]
    #[test]
    fn a_rescan_gives_no_delete_below_a_directory_that_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root, mut handler, mut batches) = root_with_a(true);
        let lib = root.join("lib");
        let b = lib.join("b.ts");
        std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o000)).unwrap();
        handler.handle_rescan(vec![root.clone()]);
        let unreadable = batches.try_recv().ok();
        std::fs::set_permissions(&lib, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(unreadable, None, "no change: the files below lib/ still exist");
        std::fs::write(&b, "a longer text").unwrap();
        handler.handle_rescan(vec![root]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: b, kind: ChangeKind::Update }]));
    }

    /// FSEvents gives the flags of a path as it has them, not as they happened: when the event with "created" was
    /// dropped (a burst of another watcher of the process) or coalesced away, the first event of a new file can say
    /// only "modified". A file that the handler does not know is new: `Create` (the Routes class of spec 7 needs it).
    #[test]
    fn an_update_of_a_file_that_is_not_known_is_a_create() {
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        let new = root.join("new.ts");
        std::fs::write(&new, "1").unwrap();
        let a = root.join("a.ts");
        std::fs::write(&a, "2").unwrap();
        handler
            .handle_events(vec![FsEvent::new(new.clone(), WatcherChangeKind::Update), FsEvent::new(a.clone(), WatcherChangeKind::Update)]);
        assert_eq!(
            batches.try_recv().ok(),
            Some(vec![FileChange { path: new.clone(), kind: ChangeKind::Create }, FileChange { path: a, kind: ChangeKind::Update }])
        );
        // A write of the known file (an event of a known file that did not change is no change).
        std::fs::write(&new, "22").unwrap();
        handler.handle_events(vec![FsEvent::new(new.clone(), WatcherChangeKind::Update)]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: new, kind: ChangeKind::Update }]));
    }

    /// Review of Task 24, item 2 (probe `probe24_watch`, made deterministic): the patch of `rolldown-notify` turns a late
    /// FSEvents removal of a path that exists into `Remove`, then `Create`, and the debouncer can flush the two in two
    /// batches. The first batch alone holds `Delete` of a directory that exists again, with files below it that the
    /// handler knew, files that are new, and files that are gone. The handler checks the path before it gives a
    /// `Delete`: the path exists, so it gives the differences below it (`Create`, `Update`, `Delete` of a file) and no
    /// `Delete` of the path. The `Create` events of the second batch then name files that the handler knows: `Update`.
    /// After the merge with the files that the session knows, no file that exists is deleted.
    #[test]
    fn a_delete_of_a_path_that_exists_again_gives_the_differences_below_it() {
        let (_dir, root, mut handler, mut batches) = root_with_a(true);
        let lib = root.join("lib");
        let (a, b, c, new) = (root.join("a.ts"), lib.join("b.ts"), lib.join("c.ts"), lib.join("new.ts"));
        std::fs::write(&c, "1").unwrap();
        handler.handle_events(vec![FsEvent::new(c.clone(), WatcherChangeKind::Create)]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: c.clone(), kind: ChangeKind::Create }]));
        // The directory is made again: `b.ts` with other bytes, `new.ts`, and no `c.ts`; `a.ts` is made again too.
        std::fs::remove_dir_all(&lib).unwrap();
        std::fs::create_dir(&lib).unwrap();
        std::fs::write(&b, "a longer text").unwrap();
        std::fs::write(&new, "1").unwrap();
        std::fs::remove_file(&a).unwrap();
        std::fs::write(&a, "another text").unwrap();
        // The first flush: the removals only.
        handler
            .handle_events(vec![FsEvent::new(lib.clone(), WatcherChangeKind::Delete), FsEvent::new(a.clone(), WatcherChangeKind::Delete)]);
        let first = batches.try_recv().expect("a batch for the first flush");
        assert_eq!(
            first,
            vec![
                FileChange { path: b.clone(), kind: ChangeKind::Update },
                FileChange { path: c.clone(), kind: ChangeKind::Delete },
                FileChange { path: new.clone(), kind: ChangeKind::Create },
                FileChange { path: a.clone(), kind: ChangeKind::Update },
            ]
        );
        // The second flush: the creates of the patch and of the walk of the new directory.
        handler.handle_events(vec![
            FsEvent::new(lib.clone(), WatcherChangeKind::Create),
            FsEvent::new(b.clone(), WatcherChangeKind::Create),
            FsEvent::new(new.clone(), WatcherChangeKind::Create),
            FsEvent::new(a.clone(), WatcherChangeKind::Create),
        ]);
        let second = batches.try_recv().expect("a batch for the second flush");
        let known: BTreeSet<PathBuf> = [a.clone(), b.clone(), c.clone()].into();
        let merged = crate::dev::change::merge(vec![first, second], &known);
        let deleted: Vec<&FileChange> = merged.iter().filter(|change| change.kind == ChangeKind::Delete).collect();
        assert_eq!(deleted, [&FileChange { path: c, kind: ChangeKind::Delete }], "{merged:#?}");
        for file in [&a, &b, &new] {
            assert!(merged.iter().any(|change| change.path == *file && change.kind != ChangeKind::Delete), "{file:?}: {merged:#?}");
        }
    }

    /// FSEvents can give, after the stream started, the events of writes that ended before it started (seen in the
    /// browser tests of Task 26: a copy of the app, then `ferrobase dev`, then a batch of `tsconfig.json`, `lib/db.ts`
    /// and the file that the test edited before the start: a new engine and a reload of a page that had just opened).
    /// The walk at the start has the stamps of those files: an event of a known file whose stamp did not change is no
    /// change. A real write after it is one.
    #[test]
    fn an_event_of_a_known_file_that_did_not_change_is_no_change() {
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        let a = root.join("a.ts");
        handler.handle_events(vec![FsEvent::new(a.clone(), WatcherChangeKind::Create), FsEvent::new(a.clone(), WatcherChangeKind::Update)]);
        assert_eq!(batches.try_recv().ok(), None);
        std::fs::write(&a, "2").unwrap();
        handler.handle_events(vec![FsEvent::new(a.clone(), WatcherChangeKind::Update)]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: a, kind: ChangeKind::Update }]));
    }

    /// Review of Task 25 (probe `probe25_link_test`): a link of a directory made again (`ln -sfn`, pnpm) gives a
    /// `Delete` of the link, which exists. The walk of that path does not go through the link, as the walk at the start
    /// does not: no `Create` comes for the files below it, and the handler does not know them.
    #[cfg(unix)]
    #[test]
    fn a_delete_of_a_link_that_exists_again_does_not_walk_through_it() {
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        let outside = ferrobase_testlog::private_tempdir();
        let real = outside.path().canonicalize().unwrap();
        std::fs::write(real.join("x.ts"), "1").unwrap();
        std::fs::create_dir(root.join("packages")).unwrap();
        let link = root.join("packages/foo");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        handler.handle_events(vec![FsEvent::new(link.clone(), WatcherChangeKind::Create)]);
        let _ = batches.try_recv();
        let known_before: Vec<PathBuf> = handler.files.paths().cloned().collect();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        handler.handle_events(vec![FsEvent::new(link.clone(), WatcherChangeKind::Delete)]);
        let through: Vec<FileChange> = batches
            .try_recv()
            .unwrap_or_default()
            .into_iter()
            .filter(|change| change.path.starts_with(&link) && change.path != link)
            .collect();
        assert_eq!(through, [], "changes through the link");
        let known: Vec<PathBuf> = handler.files.paths().filter(|file| file.starts_with(&link) && **file != link).cloned().collect();
        assert_eq!(known, Vec::<PathBuf>::new(), "files known through the link; before: {known_before:?}");
    }

    /// Review of Task 14: a file that the walk found and that is gone before its stamp is a `Delete`, not an `Update`.
    #[test]
    fn a_file_gone_between_the_walk_and_its_stamp_is_a_delete() {
        let (_dir, root, mut handler, mut batches) = root_with_a(true);
        let b = root.join("lib/b.ts");
        let gone = b.clone();
        handler.rescan(move || std::fs::remove_file(&gone).unwrap());
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: b, kind: ChangeKind::Delete }]));
    }

    /// Review of Task 14: when the walk cannot read a root, every known file stays and no `Delete` goes out.
    #[cfg(unix)]
    #[test]
    fn a_rescan_that_cannot_read_a_root_gives_no_delete() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root, mut handler, mut batches) = root_with_a(true);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        handler.handle_rescan(vec![root.clone()]);
        let unreadable = batches.try_recv().ok();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(unreadable, None, "no change: the files below the root still exist");
        assert_eq!(handler.files.paths().cloned().collect::<Vec<_>>(), [root.join("a.ts"), root.join("lib/b.ts")]);
    }

    /// Writes `count` files below `root/dir`, 100 in each directory, and gives their paths.
    fn write_many(root: &Path, dir: &str, count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|i| {
                let path = root.join(format!("{dir}/d{}/f{i}.ts", i / 100));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "1").unwrap();
                path
            })
            .collect()
    }

    /// A native build writes tens of thousands of new files (G40). The handler looks for the old side of a rename of
    /// each new file by its device and inode, not by a pass over all the known files.
    #[cfg(unix)]
    #[test]
    fn a_burst_of_new_files_is_near_linear() {
        // 2,500 known and 2,500 new files: a pass over all the known files for each new file reads more than 6 million
        // paths, far above the bound of 10,000.
        const FILES: usize = 2_500;
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        write_many(&root, "src", FILES);
        let (sender, mut batches) = unbounded_channel();
        let mut handler = Handler::new(vec![root.clone()], Vec::new(), sender);
        let new = write_many(&root, "ios/build", FILES);
        handler.handle_events(new.iter().map(|path| FsEvent::new(path.clone(), WatcherChangeKind::Create)).collect());
        let got: BTreeSet<(PathBuf, ChangeKind)> =
            batches.try_recv().expect("a batch").into_iter().map(|change| (change.path, change.kind)).collect();
        let want: BTreeSet<(PathBuf, ChangeKind)> = new.iter().map(|path| (path.clone(), ChangeKind::Create)).collect();
        assert_eq!(got, want);
        let visits = handler.files.visits();
        assert!(visits <= 4 * FILES, "visits {visits} for {FILES} events");
    }

    /// A `Delete` of a path that exists again gives the differences below that path. The handler reads only the known
    /// files below it, not every known file, for each such event (G40).
    #[test]
    fn deletes_of_paths_that_exist_again_visit_only_the_files_below_them() {
        // 5,000 known files and 1,000 deletes: a pass over all the known files for each delete reads 5 million paths, far
        // above the bound of 4,000.
        const FILES: usize = 4_000;
        const AGAIN: usize = 1_000;
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        write_many(&root, "src", FILES);
        let again = write_many(&root, "lib", AGAIN);
        let (sender, mut batches) = unbounded_channel();
        let mut handler = Handler::new(vec![root.clone()], Vec::new(), sender);
        for path in &again {
            std::fs::write(path, "a longer text").unwrap();
        }
        handler.handle_events(again.iter().map(|path| FsEvent::new(path.clone(), WatcherChangeKind::Delete)).collect());
        let got: BTreeSet<(PathBuf, ChangeKind)> =
            batches.try_recv().expect("a batch").into_iter().map(|change| (change.path, change.kind)).collect();
        let want: BTreeSet<(PathBuf, ChangeKind)> = again.iter().map(|path| (path.clone(), ChangeKind::Update)).collect();
        assert_eq!(got, want);
        let visits = handler.files.visits();
        assert!(visits <= 4 * AGAIN, "visits {visits} for {AGAIN} events");
    }

    /// The index of the device and inode follows each new stamp of a known file: a file made again (seen through a
    /// `Delete` of a path that exists again, and through an `Update`), then renamed with no event of its old side, still
    /// gives the `Delete` of its old path.
    #[cfg(unix)]
    #[test]
    fn a_rename_after_a_file_was_made_again_still_deletes_the_old_path() {
        let (_dir, root, mut handler, mut batches) = root_with_a(true);
        let (a, b) = (root.join("a.ts"), root.join("lib/b.ts"));
        for path in [&a, &b] {
            std::fs::remove_file(path).unwrap();
            std::fs::write(path, "a longer text").unwrap();
        }
        handler.handle_events(vec![FsEvent::new(a.clone(), WatcherChangeKind::Delete), FsEvent::new(b.clone(), WatcherChangeKind::Update)]);
        assert_eq!(
            batches.try_recv().ok(),
            Some(vec![FileChange { path: a.clone(), kind: ChangeKind::Update }, FileChange { path: b.clone(), kind: ChangeKind::Update }])
        );
        let (a2, b2) = (root.join("a2.ts"), root.join("lib/b2.ts"));
        std::fs::rename(&a, &a2).unwrap();
        std::fs::rename(&b, &b2).unwrap();
        handler
            .handle_events(vec![FsEvent::new(a2.clone(), WatcherChangeKind::Create), FsEvent::new(b2.clone(), WatcherChangeKind::Create)]);
        assert_eq!(
            batches.try_recv().ok(),
            Some(vec![
                FileChange { path: a, kind: ChangeKind::Delete },
                FileChange { path: a2, kind: ChangeKind::Create },
                FileChange { path: b, kind: ChangeKind::Delete },
                FileChange { path: b2, kind: ChangeKind::Create },
            ])
        );
    }

    /// The index forgets a file that leaves the handler: of two known links of one file, the one that a `Delete` named is
    /// not deleted again when the other is renamed with no event of its old side.
    #[cfg(unix)]
    #[test]
    fn a_file_that_left_the_handler_is_not_deleted_again_by_a_rename() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let (a, link, moved) = (root.join("a.ts"), root.join("link.ts"), root.join("moved.ts"));
        std::fs::write(&a, "1").unwrap();
        std::fs::hard_link(&a, &link).unwrap();
        let (sender, mut batches) = unbounded_channel();
        let mut handler = Handler::new(vec![root.clone()], Vec::new(), sender);
        std::fs::remove_file(&link).unwrap();
        handler.handle_events(vec![FsEvent::new(link.clone(), WatcherChangeKind::Delete)]);
        assert_eq!(batches.try_recv().ok(), Some(vec![FileChange { path: link, kind: ChangeKind::Delete }]));
        std::fs::rename(&a, &moved).unwrap();
        handler.handle_events(vec![FsEvent::new(moved.clone(), WatcherChangeKind::Create)]);
        assert_eq!(
            batches.try_recv().ok(),
            Some(vec![FileChange { path: a, kind: ChangeKind::Delete }, FileChange { path: moved, kind: ChangeKind::Create }])
        );
    }

    /// Ruling 5 (G40): the native projects (`ios`, `android`) and the Expo state (`.expo`) directly below a root are not
    /// walked, at the start or at a rescan. A directory with one of those names deeper down is walked.
    #[test]
    fn the_native_project_directories_below_a_root_are_not_walked() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let write = |relative: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "1").unwrap();
            path
        };
        for skipped in ["ios/build/a.m", "android/app/build/b.class", ".expo/x.json"] {
            write(skipped);
        }
        let nested = write("src/ios/c.ts");
        let main = write("main.ts");
        let (sender, mut batches) = unbounded_channel();
        let mut handler = Handler::new(vec![root.clone()], Vec::new(), sender);
        let known: BTreeSet<PathBuf> = handler.files.paths().cloned().collect();
        assert_eq!(known, BTreeSet::from([nested, main]));
        for skipped in ["ios/build/new.m", "android/app/build/new.class", ".expo/y.json"] {
            write(skipped);
        }
        handler.handle_rescan(vec![root]);
        assert_eq!(batches.try_recv().ok(), None, "a rescan does not walk the native project directories");
    }

    /// A `Delete` forgets the answers about tags below its path. The handler reads only the directories below that
    /// path, not every directory that it has an answer for, for each `Delete` (review of Task 2).
    #[test]
    fn deletes_with_many_tag_answers_visit_only_the_answers_below_them() {
        const TAGGED: usize = 20_000;
        const DELETES: usize = 2_000;
        let (_dir, root, mut handler, mut batches) = root_with_a(false);
        for i in 0..TAGGED {
            handler.tagged.insert(root.join(format!("t/d{i}")), false);
        }
        let below = root.join("gone0/sub");
        handler.tagged.insert(below.clone(), false);
        let gone: Vec<PathBuf> = (0..DELETES).map(|i| root.join(format!("gone{i}"))).collect();
        handler.handle_events(gone.iter().map(|path| FsEvent::new(path.clone(), WatcherChangeKind::Delete)).collect());
        let got: BTreeSet<(PathBuf, ChangeKind)> =
            batches.try_recv().expect("a batch").into_iter().map(|change| (change.path, change.kind)).collect();
        let want: BTreeSet<(PathBuf, ChangeKind)> = gone.iter().map(|path| (path.clone(), ChangeKind::Delete)).collect();
        assert_eq!(got, want);
        assert!(!handler.tagged.contains_key(&below), "the answer below a deleted path is forgotten");
        assert!(handler.tagged.contains_key(&root.join("t/d0")), "an answer below no deleted path stays");
        let visits = handler.visits.0 + handler.files.visits();
        assert!(visits <= 4 * DELETES, "visits {visits} for {DELETES} events");
    }
}
