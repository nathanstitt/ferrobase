//! The moves of an org between shards (plan 9-3, rulings 24-27; checklist 1, 2, 3, 20, 23).
//!
//! A move takes a place of `router.moves.concurrency` first (ruling 27), then the org lock (checklist 1), and runs in
//! this order:
//!
//! 1. The org must be open in its shard S (ruling 26: a closed org is never moved; its next open places it). A named
//!    target must be another shard that runs, does not drain and can take the org (its key, its kind of shard, room),
//!    and the org must have no operation with no end.
//! 2. The `move` row of the operation is written (checklist 23: before read-only goes on).
//! 3. The route becomes `Moving`: each new request waits for the end of the move, as for an open (ruling 25).
//! 4. `POST /org/read-only {on: true}` and `POST /org/snapshot` into `orgs/<slug>/tmp/move/` on S. A failure of one
//!    turns read-only off again and keeps the org open in S ([`MoveOutcome::KeptOld`]).
//! 5. The requests in flight to S end (at most [`DRAIN`] on the router's timer; checklist 3).
//! 6. The close in S with the drain [`DRAIN`]. The open in the target starts only after S answered the close, or after
//!    S ended (checklist 2): a close with no answer waits up to [`END_WAIT`] for the end of S; with no end the org stays
//!    with S ([`MoveError::SourceHolds`]). A close that S refuses leaves the org with S too.
//! 7. The directory goes back to the router's uid, the snapshot goes to `control/deploy/<slug>/move-<id>/` (0700), and
//!    the row becomes `closed` with the list of the files of the snapshot. Then the open in the target T (it builds
//!    first when its stamp changed, in the pool of the builds). The row ends `done` before the route opens, and the
//!    snapshot is deleted.
//! 8. When the open in T fails: the row becomes `restoring`, a shard that still holds the org closes it, the snapshot's
//!    database files are written back ([`restore_snapshot`]: only the listed files of [`RESTORABLE`], after the removal
//!    of their `-wal`, `-shm` and `-journal` files), and the org opens again in a shard of its key
//!    ([`MoveOutcome::Reverted`]; the snapshot stays [`SNAPSHOT_KEEP`]). When that fails too, the org is unavailable:
//!    the row stays `restoring`, and the start of the router and the retry of restores try again
//!    ([`Lifecycle::resolve_move`]; checklist 23, 34).
//!
//! Ruling 28 (a): a move keeps the binary of the org (`Target::Placement`, `Target::Shard`), so no migration runs and
//! the database files are the whole state to restore. The copy of `files/` and `packages/` of ruling 28 (b) is for a
//! move to another binary (plan 9-3, Task 10).
use std::{
    collections::BTreeSet,
    sync::{Arc, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::{Every, TimerError, every};
use nix::{fcntl::OFlag, sys::stat::Mode};
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;

use super::{Closed, DRAIN, Entry, Inner, LifeEvent, Lifecycle, OpenOrg, OpenParts, Opener, Route, end_kind};
use crate::{
    binaries::BinaryHash,
    fsat,
    packages::OPERATION_RESTORING,
    place::ShardChoice,
    store::{OPERATION_STARTED, OperationRow},
    supervise::{ShardHandle, ShardRefusal},
};

/// The longest wait for the end of a source shard that did not answer the close of a move (checklist 2).
pub const END_WAIT: Duration = Duration::from_secs(30);

/// The kind of the operation row of a move.
pub const MOVE_KIND: &str = "move";

/// The end state of a move whose org is open in the target.
pub const MOVE_DONE: &str = "done";

/// The end state of a move whose org stayed open in its shard.
pub const MOVE_KEPT_OLD: &str = "kept_old";

/// The end state of a move whose org opened again in a shard of its key after the open in the target failed.
pub const MOVE_REVERTED: &str = "reverted";

/// The end state of a move that left the org closed: its source shard holds it (a close that it refused or did not
/// answer), read-only did not go off, or the snapshot was not kept after the close. (A failed restore or second open
/// leaves the row `restoring`, with no end.)
pub const MOVE_FAILED: &str = "failed";

/// The directory of the snapshot of a move, below `orgs/<slug>/` (ruling 24 (b)).
pub const SNAPSHOT_DIR: &str = "tmp/move";

/// The state of a move row after the close in the source: the snapshot is in [`snapshot_dir`].
pub const MOVE_CLOSED: &str = "closed";

/// How long the snapshot of a `reverted` move stays (ruling 24).
pub const SNAPSHOT_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The directory of the snapshot of the move `id` of `slug` after the close: `control/deploy/<slug>/move-<id>/`.
#[must_use]
pub fn snapshot_dir(root: &std::path::Path, slug: &str, id: i64) -> std::path::PathBuf {
    root.join("control").join("deploy").join(slug).join(format!("move-{id}"))
}

/// One step of a restore, in its order (a test seam of the order of checklist 27).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreStep {
    /// A file of `db/` was removed: a `-wal`, `-shm` or `-journal` file of a restored database.
    Removed(String),
    /// `db/` was synced.
    SyncedDir,
    /// The temp file of this database was written and synced.
    SyncedFile(String),
    /// The temp file of this database got its name.
    Renamed(String),
}

/// The database files that a restore writes back, and that a snapshot may name (ruling 28 (a); `DATABASES` of the
/// shard's snapshot, `ferrobase/src/shard/close.rs`). The first is the main database, which each snapshot holds.
pub const RESTORABLE: [&str; 2] = ["data.sqlite", "logs.sqlite"];

/// The files of SQLite next to a database that a restore removes first: a WAL of the failed open must not apply to the
/// restored file (ruling 24).
const SIDE_FILES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// How often the sweep of the snapshots runs (ruling 24: a `reverted` snapshot stays [`SNAPSHOT_KEEP`]).
pub const SNAPSHOT_SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// The most snapshot directories that one sweep reads (ruling 36: no list of a whole tree in memory); the next sweep
/// reads the rest.
const SWEEP_MOST: usize = crate::fsat::LIST_BATCH;

/// Writes back the database files of the snapshot `snapshot` that `files` names into `<org>/data/db/` (ruling 24;
/// checklist 15, 27), with the router's uid; the caller holds the org lock, and no shard holds the org directory.
///
/// First, with no write: each name of `files` is in [`RESTORABLE`] (once, with the main database), the snapshot
/// directory (opened with no follow of a link) has mode 0700 and the user of the router, and holds exactly the files of
/// `files`, each a regular file (an extra file or a link fails the restore). Then the `-wal`, `-shm` and `-journal`
/// files of each restored database are removed from `db/`, and `db/` is synced. Then each file goes into a temp file of
/// `db/` (opened with `O_CREAT | O_EXCL | O_NOFOLLOW`), which is synced and renamed to its name; at the end `db/` is
/// synced. Each step is by descriptor, with no follow of a link (`data/` and `db/` included).
///
/// # Errors
///
/// `InvalidData` for a snapshot that a check refuses; the error of the system.
pub fn restore_snapshot(org: &std::path::Path, snapshot: &std::path::Path, files: &[String]) -> std::io::Result<()> {
    restore_snapshot_with(org, snapshot, files, &mut |_| {})
}

/// [`restore_snapshot`] that records each step in `steps` (a test seam of the order of checklist 27).
///
/// # Errors
///
/// As [`restore_snapshot`].
#[cfg(feature = "test-support")]
pub fn restore_snapshot_traced(
    org: &std::path::Path,
    snapshot: &std::path::Path,
    files: &[String],
    steps: &mut Vec<RestoreStep>,
) -> std::io::Result<()> {
    restore_snapshot_with(org, snapshot, files, &mut |step| steps.push(step))
}

/// Copies the listed database files of the snapshot `source` into the new directory `dest`, as the keep of a snapshot
/// does on another file system (a test seam of that copy; see `copy_listed`).
///
/// # Errors
///
/// `InvalidInput` for a `dest` with no parent or name; as the copy.
#[cfg(feature = "test-support")]
pub fn copy_snapshot_files(source: &std::path::Path, dest: &std::path::Path, files: &[String], bound: u64) -> std::io::Result<()> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "the copy has no parent or no name");
    let (Some(parent), Some(name)) = (dest.parent(), dest.file_name().and_then(std::ffi::OsStr::to_str)) else { return Err(invalid()) };
    copy_listed(&fsat::open_dir_path(source)?, &fsat::open_dir_path(parent)?, name, files, bound)
}

/// [`restore_snapshot`], which gives each step to `step`.
fn restore_snapshot_with(
    org: &std::path::Path,
    snapshot: &std::path::Path,
    files: &[String],
    step: &mut dyn FnMut(RestoreStep),
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let refuse = |what: String| Error::new(ErrorKind::InvalidData, what);
    let mut wanted = BTreeSet::new();
    for name in files {
        if !RESTORABLE.contains(&name.as_str()) {
            return Err(refuse(format!("the snapshot names the file {name:?}, which a restore does not write")));
        }
        if !wanted.insert(name.as_str()) {
            return Err(refuse(format!("the snapshot names the file {name:?} twice")));
        }
    }
    if !wanted.contains(RESTORABLE[0]) {
        return Err(refuse("the snapshot has no main database".to_string()));
    }
    let dir = fsat::open_dir_path(snapshot)?;
    let facts = fsat::facts_of(&dir)?;
    if facts.mode & 0o7777 != 0o700 || facts.uid != nix::unistd::geteuid().as_raw() {
        return Err(refuse(format!("the snapshot directory has the mode {:04o} and the user {}", facts.mode, facts.uid)));
    }
    // One more name than the list: an extra entry is seen with no read of a whole directory.
    let mut seen = BTreeSet::new();
    for name in fsat::names_first(&dir, wanted.len() + 1)? {
        let text = fsat::text_of(&name);
        if !wanted.contains(text.as_str()) {
            return Err(refuse(format!("the snapshot holds {text:?}, which its answer does not name")));
        }
        if fsat::facts_at(&dir, fsat::os(&name))?.map(|found| found.kind) != Some(fsat::Kind::File) {
            return Err(refuse(format!("{text:?} of the snapshot is not a regular file")));
        }
        seen.insert(text);
    }
    if seen.len() != wanted.len() {
        return Err(refuse("a file that the snapshot names is not in it".to_string()));
    }
    // Each source is open before the first change of `db/`.
    let mut sources = Vec::new();
    for name in &wanted {
        let source = fsat::component(std::ffi::OsStr::new(name))?;
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
        let fd = nix::fcntl::openat(&dir, source.as_c_str(), flags, Mode::empty()).map_err(fsat::io_error)?;
        let facts = fsat::facts_of(&fd)?;
        if facts.kind != fsat::Kind::File {
            return Err(refuse(format!("{name:?} of the snapshot changed its kind")));
        }
        // A second name of the file (a hard link that a shard made) can be a file outside the snapshot (M5).
        if facts.nlink != 1 {
            return Err(refuse(format!("{name:?} of the snapshot has {} names", facts.nlink)));
        }
        sources.push((*name, std::fs::File::from(fd)));
    }
    let org = fsat::open_dir_path(org)?;
    let data = fsat::open_dir(&org, std::ffi::OsStr::new("data"))?;
    let db_name = std::ffi::OsStr::new("db");
    if fsat::facts_at(&data, db_name)?.is_none() {
        fsat::mkdir_at(&data, db_name, 0o700)?;
        std::fs::File::from(data.try_clone()?).sync_all()?;
    }
    let db = fsat::open_dir(&data, db_name)?;
    for (name, _) in &sources {
        for suffix in SIDE_FILES {
            let side = format!("{name}{suffix}");
            if fsat::facts_at(&db, std::ffi::OsStr::new(&side))?.is_some() {
                fsat::unlink_at(&db, std::ffi::OsStr::new(&side))?;
                step(RestoreStep::Removed(side));
            }
        }
    }
    std::fs::File::from(db.try_clone()?).sync_all()?;
    step(RestoreStep::SyncedDir);
    for (name, mut source) in sources {
        let temp = format!(".{name}.restore");
        // A temp file that a cut restore left goes first.
        fsat::unlink_at(&db, std::ffi::OsStr::new(&temp))?;
        let temp_c = fsat::component(std::ffi::OsStr::new(&temp))?;
        let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let fd = nix::fcntl::openat(&db, temp_c.as_c_str(), flags, Mode::from_bits_truncate(0o600)).map_err(fsat::io_error)?;
        let mut out = std::fs::File::from(fd);
        std::io::copy(&mut source, &mut out)?;
        out.sync_all()?;
        step(RestoreStep::SyncedFile(name.to_string()));
        nix::fcntl::renameat(&db, temp_c.as_c_str(), &db, name).map_err(fsat::io_error)?;
        step(RestoreStep::Renamed(name.to_string()));
    }
    std::fs::File::from(db).sync_all()?;
    step(RestoreStep::SyncedDir);
    Ok(())
}

/// Moves the snapshot `orgs/<slug>/tmp/move/` to [`snapshot_dir`] (ruling 24, step 6): a rename, or on `EXDEV` the
/// bounded copy of the package operations (at most `bound` bytes) and a remove. The new directory gets the mode 0700
/// and its entries are synced. The caller holds the org lock, and the org directory is with the router's uid.
///
/// # Errors
///
/// `InvalidData` when `tmp/move` is not a directory; the error of the system.
fn keep_snapshot_files(root: &std::path::Path, slug: &str, id: i64, files: &[String], bound: u64) -> std::io::Result<()> {
    let tmp_path = root.join("orgs").join(slug).join("tmp");
    let tmp = fsat::open_dir_path(&tmp_path)?;
    let source = std::ffi::OsStr::new("move");
    if fsat::facts_at(&tmp, source)?.map(|found| found.kind) != Some(fsat::Kind::Dir) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "the snapshot is not a directory"));
    }
    let control_path = root.join("control");
    let control = fsat::open_dir_path(&control_path)?;
    let deploy_path = control_path.join("deploy");
    let deploy = fsat::open_dir_path_made(&deploy_path, 0o700)?;
    let slug_dir = fsat::open_dir_path_made(&deploy_path.join(slug), 0o700)?;
    fsat::chmod_fd(&slug_dir, 0o700)?;
    let name = format!("move-{id}");
    let os_name = std::ffi::OsStr::new(&name);
    // A copy that a stop cut goes first.
    fsat::remove_tree(&slug_dir, os_name)?;
    match nix::fcntl::renameat(&tmp, "move", &slug_dir, name.as_str()) {
        Ok(()) => {}
        Err(nix::errno::Errno::EXDEV) => {
            copy_listed(&fsat::open_dir(&tmp, source)?, &slug_dir, &name, files, bound)?;
            fsat::remove_tree(&tmp, source)?;
        }
        Err(errno) => return Err(fsat::io_error(errno)),
    }
    let moved = fsat::open_dir(&slug_dir, os_name)?;
    fsat::chmod_fd(&moved, 0o700)?;
    // M4: no file that the shard parked outside its org directory stays for the keep time.
    strip_unlisted(&moved, files)?;
    std::fs::File::from(moved).sync_all()?;
    std::fs::File::from(slug_dir).sync_all()?;
    std::fs::File::from(deploy).sync_all()?;
    std::fs::File::from(control).sync_all()?;
    std::fs::File::from(tmp).sync_all()
}

/// The names of `files` that a restore writes: each listed name that is in [`RESTORABLE`].
fn listed_databases(files: &[String]) -> BTreeSet<&str> {
    files.iter().map(String::as_str).filter(|name| RESTORABLE.contains(name)).collect()
}

/// Removes each entry of the snapshot directory `dir` that is not a listed database file of `files` (M4), and each
/// listed name that is not a regular file (R4: a directory or a link), with no follow of a link. Each pass reads at
/// most [`fsat::LIST_BATCH`] names more than it keeps, so no list of a whole directory is in memory; each pass removes
/// at least one entry until none is left to remove.
///
/// # Errors
///
/// The error of the system.
fn strip_unlisted(dir: &std::os::fd::OwnedFd, files: &[String]) -> std::io::Result<()> {
    strip_unlisted_racing(dir, files, &mut || {})
}

/// [`strip_unlisted`], with `after_list` run after each list of the names (the seam of the test of a name that goes
/// between the list and the check).
fn strip_unlisted_racing(dir: &std::os::fd::OwnedFd, files: &[String], after_list: &mut dyn FnMut()) -> std::io::Result<()> {
    let wanted = listed_databases(files);
    loop {
        let names = fsat::names_first(dir, wanted.len() + fsat::LIST_BATCH)?;
        after_list();
        let mut extra: Vec<&std::ffi::CString> = Vec::new();
        for name in &names {
            let listed = wanted.contains(fsat::text_of(name).as_str());
            // A name that went since the list needs nothing.
            let kind = fsat::facts_at(dir, fsat::os(name))?.map(|facts| facts.kind);
            if kind.is_some_and(|kind| !listed || kind != fsat::Kind::File) {
                extra.push(name);
            }
        }
        if extra.is_empty() {
            return Ok(());
        }
        for name in extra {
            // A name that went since the check is done too: `remove_tree` gives no error for it.
            fsat::remove_tree(dir, fsat::os(name))?;
        }
        std::fs::File::from(dir.try_clone()?).sync_all()?;
    }
}

/// The copy of a snapshot to another file system (`EXDEV`): the listed database files of `files` of the directory
/// `source` go into the new directory `name` of `parent` (0700), through `<name>.part`, with at most `bound` bytes in
/// all. More names than [`RESTORABLE`] holds fail (M3: a count bound), and so does a listed file that is not a regular
/// file with one name; each open is with no follow of a link. A failed copy leaves no directory.
///
/// # Errors
///
/// `InvalidData` for a refused snapshot or a copy over the bound; the error of the system.
fn copy_listed(
    source: &std::os::fd::OwnedFd,
    parent: &std::os::fd::OwnedFd,
    name: &str,
    files: &[String],
    bound: u64,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Read as _};
    if files.len() > RESTORABLE.len() {
        return Err(Error::new(ErrorKind::InvalidData, format!("the snapshot names {} files", files.len())));
    }
    let part = format!("{name}.part");
    let part_name = std::ffi::OsStr::new(&part);
    fsat::remove_tree(parent, part_name)?;
    fsat::mkdir_at(parent, part_name, 0o700)?;
    let copied = (|| -> std::io::Result<()> {
        let dest = fsat::open_dir(parent, part_name)?;
        fsat::chmod_fd(&dest, 0o700)?;
        let mut left = bound;
        for file in listed_databases(files) {
            let c_name = fsat::component(std::ffi::OsStr::new(file))?;
            let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
            let fd = nix::fcntl::openat(source, c_name.as_c_str(), flags, Mode::empty()).map_err(fsat::io_error)?;
            let facts = fsat::facts_of(&fd)?;
            if facts.kind != fsat::Kind::File || facts.nlink != 1 {
                return Err(Error::new(ErrorKind::InvalidData, format!("{file:?} of the snapshot is not a regular file with one name")));
            }
            let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
            let out = nix::fcntl::openat(&dest, c_name.as_c_str(), flags, Mode::from_bits_truncate(0o600)).map_err(fsat::io_error)?;
            let mut out = std::fs::File::from(out);
            let written = std::io::copy(&mut std::fs::File::from(fd).take(left.saturating_add(1)), &mut out)?;
            left = left.checked_sub(written).ok_or_else(|| Error::new(ErrorKind::InvalidData, "the snapshot is larger than the bound"))?;
            out.sync_all()?;
        }
        std::fs::File::from(dest).sync_all()
    })();
    if let Err(error) = copied {
        fsat::remove_tree(parent, part_name)?;
        return Err(error);
    }
    nix::fcntl::renameat(parent, part.as_str(), parent, name).map_err(fsat::io_error)?;
    std::fs::File::from(parent.try_clone()?).sync_all()
}

/// Removes the entries of the operation `id` of `slug` with the prefix `prefix` ([`entry_names`]), with no follow of a
/// link; an absent one is no error.
///
/// # Errors
///
/// The error of the system.
pub(super) fn remove_snapshot_files(root: &std::path::Path, slug: &str, prefix: &str, id: i64) -> std::io::Result<()> {
    let slug_path = root.join("control").join("deploy").join(slug);
    match std::fs::symlink_metadata(&slug_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let slug_dir = fsat::open_dir_path(&slug_path)?;
    for name in entry_names(prefix, id) {
        fsat::remove_tree(&slug_dir, std::ffi::OsStr::new(&name))?;
    }
    std::fs::File::from(slug_dir).sync_all()
}

/// Removes the entry `name` of `control/deploy/<slug>/` (a snapshot, a cut copy or a link), with no follow of a link.
///
/// # Errors
///
/// The error of the system.
fn remove_deploy_entry(root: &std::path::Path, slug: &str, name: &str) -> std::io::Result<()> {
    let slug_dir = fsat::open_dir_path(&root.join("control").join("deploy").join(slug))?;
    fsat::remove_tree(&slug_dir, std::ffi::OsStr::new(name))?;
    std::fs::File::from(slug_dir).sync_all()
}

/// The trees of `data/` that a move to another binary and a pre-open copy copy as well as the databases (ruling 28
/// (b)): each goes to `<entry>-<tree>` beside the snapshot `<entry>`.
pub(super) const TREES: [&str; 2] = ["files", "packages"];

/// One entry of `control/deploy/<slug>/` that the sweep checks: `move-<id>` or `upgrade-<id>` (any kind: a directory,
/// or a link or a file that has the name of one), the copy of a tree `<that>-files` or `<that>-packages`, or the cut
/// copy `<one of them>.part`.
#[derive(Debug, Clone)]
struct SnapshotEntry {
    slug: String,
    name: String,
    /// The kind of the operation whose entry this is: [`MOVE_KIND`] or `upgrade_copy`.
    kind: &'static str,
    id: i64,
    part: bool,
}

impl SnapshotEntry {
    /// The entry of the name `name` of the slug `slug`, when the name has one of the forms of [`SnapshotEntry`].
    fn of(slug: &str, name: &str) -> Option<SnapshotEntry> {
        let (kind, rest) = match name.strip_prefix("move-") {
            Some(rest) => (MOVE_KIND, rest),
            None => (super::UPGRADE_COPY_KIND, name.strip_prefix("upgrade-")?),
        };
        let (rest, part) = match rest.strip_suffix(".part") {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        let number = TREES.iter().find_map(|tree| rest.strip_suffix(&format!("-{tree}"))).unwrap_or(rest);
        // Only the digits of an id: `move-+1` and `move-01` are no names of the router.
        let id = number.parse::<i64>().ok().filter(|id| *id >= 0 && id.to_string() == number)?;
        Some(SnapshotEntry { slug: slug.to_string(), name: name.to_string(), kind, id, part })
    }
}

/// The directory `control/deploy/<slug>/` of the snapshots and copies of the org `slug`.
pub(super) fn deploy_dir(root: &std::path::Path, slug: &str) -> std::path::PathBuf {
    root.join("control").join("deploy").join(slug)
}

/// Copies each tree of [`TREES`] that `data` holds into `<deploy>/<prefix>-<tree>` ([`crate::packages::copy_data`]:
/// no follow of a link, mode 0700, at most `bound` bytes for each tree), and gives the names of the copied trees.
///
/// # Errors
///
/// The error of the system; `FileTooLarge` over the bound.
pub(super) fn copy_trees(data: &std::path::Path, deploy: &std::path::Path, prefix: &str, bound: u64) -> std::io::Result<Vec<String>> {
    let mut copied = Vec::new();
    for tree in TREES {
        let source = data.join(tree);
        match std::fs::symlink_metadata(&source) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        crate::packages::copy_data(&source, &deploy.join(format!("{prefix}-{tree}")), bound)?;
        copied.push(tree.to_string());
    }
    Ok(copied)
}

/// Removes each database of [`RESTORABLE`] that `files` does not name from `<org>/data/db/`, with its side files
/// ([`SIDE_FILES`]): the org had no such database at the copy (M-6). By descriptor, with no follow of a link; an org
/// with no `data/db/` has nothing to remove.
///
/// # Errors
///
/// The error of the system.
pub(super) fn remove_unlisted_databases(org: &std::path::Path, files: &[String]) -> std::io::Result<()> {
    let data = fsat::open_dir(fsat::open_dir_path(org)?, std::ffi::OsStr::new("data"))?;
    let db_name = std::ffi::OsStr::new("db");
    if fsat::facts_at(&data, db_name)?.is_none() {
        return Ok(());
    }
    let db = fsat::open_dir(&data, db_name)?;
    for name in RESTORABLE.iter().filter(|name| !files.iter().any(|file| file == *name)) {
        fsat::unlink_at(&db, std::ffi::OsStr::new(name))?;
        for suffix in SIDE_FILES {
            fsat::unlink_at(&db, std::ffi::OsStr::new(&format!("{name}{suffix}")))?;
        }
    }
    std::fs::File::from(db).sync_all()
}

/// Puts the trees `trees` back into `data` from `<deploy>/<prefix>-<tree>` ([`crate::packages::restore_data`]), and
/// removes each other tree of [`TREES`] from `data`: the org had none of it at the copy.
///
/// # Errors
///
/// The error of the system.
pub(super) fn restore_trees(data: &std::path::Path, deploy: &std::path::Path, prefix: &str, trees: &[String]) -> std::io::Result<()> {
    for tree in TREES {
        if trees.iter().any(|copied| copied == tree) {
            crate::packages::restore_data(&data.join(tree), &deploy.join(format!("{prefix}-{tree}")))?;
            continue;
        }
        match std::fs::symlink_metadata(data.join(tree)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        fsat::remove_tree(&fsat::open_dir_path(data)?, std::ffi::OsStr::new(tree))?;
    }
    Ok(())
}

/// The names of the entries of the operation `id` below `control/deploy/<slug>/` with the prefix `prefix` (`move` or
/// `upgrade`): the snapshot, the copies of [`TREES`], and their cut copies.
pub(super) fn entry_names(prefix: &str, id: i64) -> Vec<String> {
    let mut names = vec![format!("{prefix}-{id}")];
    names.extend(TREES.iter().map(|tree| format!("{prefix}-{id}-{tree}")));
    let parts: Vec<String> = names.iter().map(|name| format!("{name}.part")).collect();
    names.extend(parts);
    names
}

/// What the sweep of the snapshots leaves out of its list: none of it counts toward [`SWEEP_MOST`].
struct SweepSkip<'a> {
    /// The moves whose snapshots stay (M1).
    kept: &'a BTreeSet<i64>,
    /// The highest id of the operations before the list (R5): an entry of a higher id can be the snapshot of a move
    /// that began after it, so the sweep, which holds no org lock, does not touch it.
    highest: i64,
    /// The entries (the slug and the name) that an earlier sweep could not remove (R5).
    unremovable: &'a BTreeSet<(String, String)>,
}

impl SweepSkip<'_> {
    /// True when the sweep checks `entry`.
    fn checks(&self, entry: &SnapshotEntry) -> bool {
        (entry.part || !self.kept.contains(&entry.id))
            && entry.id <= self.highest
            && !self.unremovable.contains(&(entry.slug.clone(), entry.name.clone()))
    }
}

/// The entries of `control/deploy/*/` (of the slug `only`, when given) that the sweep checks: each `move-<id>.part`
/// and each `move-<id>` that `skip` does not leave out. At most [`SWEEP_MOST`]; each directory is read in batches of at
/// most `LIST_BATCH` names, so the next sweep reads the rest.
///
/// # Errors
///
/// The error of the system.
fn list_snapshots(root: &std::path::Path, only: Option<&str>, skip: &SweepSkip<'_>) -> std::io::Result<Vec<SnapshotEntry>> {
    let deploy_path = root.join("control").join("deploy");
    // No operation made `deploy/` yet: there is no snapshot.
    match std::fs::symlink_metadata(&deploy_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let deploy = fsat::open_dir_path(&deploy_path)?;
    let mut found = Vec::new();
    fsat::for_each_name(&deploy, None, |slug| -> std::io::Result<()> {
        let Ok(text) = slug.to_str().map(str::to_string) else { return Ok(()) };
        if found.len() >= SWEEP_MOST
            || only.is_some_and(|only| only != text)
            || fsat::facts_at(&deploy, fsat::os(&slug))?.map(|facts| facts.kind) != Some(fsat::Kind::Dir)
        {
            return Ok(());
        }
        let dir = fsat::open_dir(&deploy, fsat::os(&slug))?;
        fsat::for_each_name(&dir, None, |entry| -> std::io::Result<()> {
            let found_entry = entry.to_str().ok().and_then(|name| SnapshotEntry::of(&text, name));
            if let Some(found_entry) = found_entry
                && skip.checks(&found_entry)
                && found.len() < SWEEP_MOST
            {
                found.push(found_entry);
            }
            Ok(())
        })
    })?;
    Ok(found)
}

/// The note of a move row after the close in the source (state [`MOVE_CLOSED`], then `restoring`): the files of the
/// snapshot, which the restore writes back, the build of the org before the move, and for the move of a plan change
/// the plans of that change, which the reopen after a restore uses (ruling 24).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ClosedNote {
    files: Vec<String>,
    build: Option<String>,
    hash: Option<String>,
    /// Only for the move of `org plan --now` (R1): a move that is no plan change does not touch the plan.
    plan: Option<PlanChange>,
    /// Only for a move to another binary (9-3 ruling 30): the binary and the copied trees.
    #[serde(default)]
    binary: Option<BinaryChange>,
}

/// The binary of a move to another binary, and the trees of `data/` that it copied (ruling 28 (b)).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct BinaryChange {
    /// The binary of the target (`None`: the default binary); `orgs.binary` gets it when the move is done.
    to: Option<String>,
    /// The names of [`TREES`] that the org had at the close, each copied to `move-<id>-<tree>`; a restore puts them back
    /// and removes a tree that is not listed.
    trees: Vec<String>,
}

/// The plans of the plan change of a move (R1).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PlanChange {
    /// The plan before the change, which a revert puts back.
    before: String,
    /// The plan that the move applies: a revert puts `before` back only while the row still has this plan.
    applied: String,
}

/// The time `duration` in ms on a clock of ms.
fn ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Where a move takes an org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A shard of the key of the org that the placement picks, not the shard of the org now; a new shard can start.
    Placement,
    /// The running shard with this name, of the key of the org.
    Shard(String),
    /// A shard of the key of the org with the binary `bin/ferrobase-<hex>` (`None`: the default binary) that the
    /// placement picks (plan 9-3, ruling 30). `orgs.binary` changes only when the move is done.
    Binary(Option<BinaryHash>),
}

/// Where a move takes an org, inside the lifecycle.
#[derive(Debug, Clone)]
pub(super) enum Dest {
    /// [`Target::Placement`].
    Placement,
    /// [`Target::Shard`].
    Named(String),
    /// Each shard of the key, also the source (a plan change: it applies the new plan, not a new place), with the plan
    /// before the change: a revert puts it back.
    Plan(Option<String>),
    /// [`Target::Binary`]: a shard of the key of the org with this binary (`None`: the default binary).
    Binary(Option<String>),
}

impl From<Target> for Dest {
    fn from(target: Target) -> Dest {
        match target {
            Target::Placement => Dest::Placement,
            Target::Shard(name) => Dest::Named(name),
            Target::Binary(hash) => Dest::Binary(hash.map(String::from)),
        }
    }
}

/// How a move ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    /// The org is open in the target.
    Done,
    /// The org stayed open in its shard: read-only or the snapshot failed, and read-only is off again.
    KeptOld,
    /// The open in the target failed; the org is open again in a shard of its key.
    Reverted,
}

impl MoveOutcome {
    /// The fixed code of the outcome: `done`, `kept_old` or `reverted`.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            MoveOutcome::Done => MOVE_DONE,
            MoveOutcome::KeptOld => MOVE_KEPT_OLD,
            MoveOutcome::Reverted => MOVE_REVERTED,
        }
    }
}

/// Why a move did not run or did not end. Its text names no secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoveError {
    /// The org is not open (ruling 26: a closed org is never moved).
    #[error("the org is not open; a closed org is not moved, its next open places it")]
    NotOpen,
    /// The root helper is lost or recovers.
    #[error("the root helper is lost or recovers; try the move again later")]
    Halted,
    /// The target is the shard of the org.
    #[error("the target is the shard of the org")]
    SameShard,
    /// No shard with the name of the target runs, or it drains.
    #[error("no shard with this name runs, or it drains")]
    UnknownShard,
    /// The named shard runs, but it cannot take the org: another key (app or binary), a shard of one org of another
    /// plan kind, or no room.
    #[error("the named shard cannot take this org: another key, a shard of one other org, or no room")]
    WrongShard,
    /// The org has an operation with no end.
    #[error("an operation of the org has no end")]
    Busy,
    /// The store cannot be read or written.
    #[error("the store failed: {0}")]
    Store(String),
    /// The source shard refused the close: it holds the org (with read-only on) until a later close or its end.
    #[error("the source shard refused the close: {0}")]
    CloseRefused(String),
    /// The source shard did not answer the close and did not end in [`END_WAIT`]: it holds the org.
    #[error("the source shard did not answer the close and did not end; it holds the org")]
    SourceHolds,
    /// Read-only did not go off again after a failed step; the org was closed in its shard, so its next open is
    /// writable.
    #[error("read-only did not go off again; the org is closed")]
    ReadOnlyStuck,
    /// The snapshot could not go below `control/deploy/` after the close: no target opens; the org is closed with the
    /// data of its close, and its next request opens it.
    #[error("the snapshot was not kept after the close; the org is closed, and its next request opens it")]
    SnapshotNotKept,
    /// The open in the target failed, and the restore of the snapshot or the second open failed too: the org is
    /// unavailable, and its row stays `restoring` until a restore and an open pass (checklist 34).
    #[error("the org did not open in the target or again after the restore; it is unavailable until its restore ends")]
    Unavailable,
    /// The task of the move stopped (the router stops).
    #[error("the move stopped: {0}")]
    Stopped(String),
    /// The pre-open copy of a closed org failed (9-3 ruling 31): the org keeps its binary, and its copy is removed.
    #[error("the pre-open copy failed: {0}")]
    CopyFailed(String),
}

impl MoveError {
    /// The fixed code of the error.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            MoveError::NotOpen => "not_open",
            MoveError::Halted => "halted",
            MoveError::SameShard => "same_shard",
            MoveError::UnknownShard => "unknown_shard",
            MoveError::WrongShard => "wrong_shard",
            MoveError::Busy => "busy",
            MoveError::Store(_) => "store",
            MoveError::CloseRefused(_) => "close_refused",
            MoveError::SourceHolds => "source_holds",
            MoveError::ReadOnlyStuck => "read_only_stuck",
            MoveError::SnapshotNotKept => "snapshot_not_kept",
            MoveError::Unavailable => "unavailable",
            MoveError::Stopped(_) => "stopped",
            MoveError::CopyFailed(_) => "copy_failed",
        }
    }

    /// The HTTP status of the error in an admin answer.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            MoveError::NotOpen | MoveError::Busy | MoveError::WrongShard => 409,
            MoveError::SameShard => 400,
            MoveError::UnknownShard => 404,
            MoveError::Store(_) => 500,
            _ => 503,
        }
    }
}

/// What a drain did (ruling 26).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DrainOutcome {
    /// The orgs that left the shard, in order.
    pub moved: Vec<String>,
    /// The orgs that the shard still holds.
    pub stayed: Vec<String>,
    /// True when the shard held no org at the end and was stopped.
    pub stopped: bool,
}

impl Lifecycle {
    /// Moves the open org `slug` to `target` (ruling 24), on its own task: a caller that goes away does not stop it
    /// half way. It waits for a place of `router.moves.concurrency`, then for the org lock.
    ///
    /// # Errors
    ///
    /// A [`MoveError`].
    pub async fn move_org(&self, slug: &str, target: Target) -> Result<MoveOutcome, MoveError> {
        let (inner, slug) = (Arc::clone(&self.inner), slug.to_string());
        let task = ferrobase_spawn::spawn(async move {
            let _place = inner.move_place(&slug).await;
            let entry = inner.entry(&slug);
            let _org = entry.lock.lock().await;
            inner.move_locked(&entry, Dest::from(target)).await
        });
        task.await.map_err(|error| MoveError::Stopped(error.to_string()))?
    }

    /// `shard drain <name>` (ruling 26): from now on the shard gets no new org; each org that it holds moves to another
    /// shard of its key, one at a time; a closed org that it still holds is closed there. When it holds no org at the
    /// end, it is stopped. An org that stays keeps the shard running, and the shard keeps draining. The drain runs on its
    /// own task: a caller that goes away does not stop it between two orgs.
    ///
    /// # Errors
    ///
    /// [`MoveError::UnknownShard`] when no running shard has the name.
    pub async fn drain_shard(&self, name: &str) -> Result<DrainOutcome, MoveError> {
        let Some((handle, orgs)) = self.inner.placement.drain(name) else { return Err(MoveError::UnknownShard) };
        let lifecycle = self.clone();
        let task = ferrobase_spawn::spawn(async move { lifecycle.drain_orgs(handle, orgs).await });
        task.await.map_err(|error| MoveError::Stopped(error.to_string()))
    }

    /// The moves of the orgs `orgs` of the draining shard `handle`, then its stop when it holds no org.
    async fn drain_orgs(&self, handle: ShardHandle, orgs: BTreeSet<String>) -> DrainOutcome {
        let name = handle.name.as_str();
        tracing::info!(shard = %name, orgs = orgs.len(), "the shard drains: its orgs move to other shards");
        let mut moved = Vec::new();
        for slug in orgs {
            match self.move_org(&slug, Target::Placement).await {
                Err(MoveError::NotOpen) => {
                    // A close that failed before can leave the org with the shard: the close frees it there.
                    if let Err(error) = self.close(&slug).await {
                        tracing::warn!(org = %slug, shard = %name, error = %error, "a closed org of a shard that drains was not freed there");
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(org = %slug, shard = %name, code = error.code(), error = %error, "an org of a shard that drains did not move");
                }
            }
            if !self.inner.placement.holds(&slug, handle.generation) {
                moved.push(slug);
            }
        }
        let stayed: Vec<String> = self.inner.placement.orgs_of(handle.generation).unwrap_or_default().into_iter().collect();
        let stopped = stayed.is_empty();
        if stopped {
            self.inner.shards.stop(&handle).await;
            tracing::info!(shard = %name, "the shard drained and stops");
        } else {
            tracing::warn!(shard = %name, stayed = ?stayed, "the shard did not drain: orgs stay in it");
        }
        DrainOutcome { moved, stayed, stopped }
    }

    /// Deletes each entry of `control/deploy/*/` named as a snapshot of a move whose time is over (ruling 24; C3, M1):
    /// the snapshot of a move that ended `reverted` [`SNAPSHOT_KEEP`] after its end; at once the snapshot of a move that
    /// ended in another state, an entry `move-<id>` that no move row names (an orphan, also a link or a file of that
    /// name), and a cut copy `move-<id>.part` of a move that ended or that no row names. The snapshot and the copy of a
    /// move with no end stay, and so does each other name. The sweep holds no org lock, so an entry whose id is above
    /// the highest id of the operations before the list stays (R5): it can be the snapshot of a later move. Each delete
    /// is with no follow of a link and has one `info` line. Gives the count of deleted entries. A failure has one `warn`
    /// line; an entry that cannot be removed is skipped until the next start of the router.
    pub async fn sweep_snapshots(&self) -> usize {
        self.inner.sweep_snapshots_in(None).await
    }

    /// Runs [`Lifecycle::sweep_snapshots`] every [`SNAPSHOT_SWEEP_EVERY`] on the router's timer, until the drop of the
    /// returned [`Every`].
    ///
    /// # Errors
    ///
    /// None in practice: the period is not 0.
    pub fn start_snapshot_sweep(&self) -> Result<Every, TimerError> {
        let lifecycle = self.clone();
        every("move snapshots", Arc::clone(&self.inner.timer), SNAPSHOT_SWEEP_EVERY, move || {
            let lifecycle = lifecycle.clone();
            Box::pin(async move {
                lifecycle.sweep_snapshots().await;
            })
        })
    }

    /// Ends the `move` row `operation` of the org `slug` that a stop of the router cut, or whose restore failed
    /// (checklist 23, ruling 24); the start of the router and the retry of the failed restores call it. It runs on its
    /// own task under the org lock.
    ///
    /// - `started` (read-only went on, or not; S did not close the org): the data did not change after read-only. When
    ///   the org is open in a shard that runs, read-only goes off there (or, when that fails, the org closes there);
    ///   with no such shard (a stop of the router ends its shards) there is nothing to do. The row ends `kept_old`.
    /// - `closed` or `restoring` (S closed the org; the snapshot is in [`snapshot_dir`]): the snapshot is written back
    ///   and the org opens; the row ends `reverted`. When that fails, the org is unavailable and the row stays
    ///   `restoring` (one `error` line). When the org is open already (the end of the row was not written), the row
    ///   ends with no restore.
    pub async fn resolve_move(&self, slug: &str, operation: &OperationRow) {
        let (inner, slug, id) = (Arc::clone(&self.inner), slug.to_string(), operation.id);
        let task = ferrobase_spawn::spawn(async move {
            let entry = inner.entry(&slug);
            let _org = entry.lock.lock().await;
            inner.resolve_move_locked(&entry, id).await;
        });
        if let Err(error) = task.await {
            tracing::error!(operation = id, error = %error, "the end of a cut move stopped; the next start tries again");
        }
    }
}

impl Inner {
    /// A place of `router.moves.concurrency` for a move of `slug` (ruling 27).
    pub(super) async fn move_place(&self, slug: &str) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = Arc::clone(&self.moves).try_acquire_owned() {
            self.emit(|| LifeEvent::MoveRuns { slug: slug.to_string() });
            return Some(permit);
        }
        self.emit(|| LifeEvent::MoveWaits { slug: slug.to_string() });
        // The semaphore is never closed.
        Arc::clone(&self.moves).acquire_owned().await.ok()
    }

    /// The open org of `entry`, when its route is open and its shard runs.
    pub(super) fn open_now(&self, entry: &Entry) -> Option<Arc<OpenOrg>> {
        match &entry.state().route {
            Route::Open(open) if !open.handle.has_ended() => Some(Arc::clone(open)),
            _ => None,
        }
    }

    /// Sets the open route of `entry` to `Moving` and gives the open org; `None`, and no change, when it is not open.
    pub(super) fn begin_move(&self, entry: &Entry) -> Option<Arc<OpenOrg>> {
        let open = {
            let mut state = entry.state();
            let open = match &state.route {
                Route::Open(open) if !open.handle.has_ended() => Arc::clone(open),
                _ => return None,
            };
            // The poll of the events goes on: the org is still open in its shard until the close.
            state.route = Route::Moving;
            open
        };
        entry.changed.send_modify(|count| *count = count.wrapping_add(1));
        Some(open)
    }

    /// The move of the org of `entry` to `dest`; the caller holds a place of the moves and the org lock. After it, the
    /// sweep of the snapshots of that org runs (C3): an orphan of the org does not wait for the next start.
    pub(super) async fn move_locked(&self, entry: &Entry, dest: Dest) -> Result<MoveOutcome, MoveError> {
        let outcome = self.move_steps(entry, dest).await;
        self.sweep_snapshots_in(Some(entry.slug.clone())).await;
        outcome
    }

    /// The steps of [`Inner::move_locked`].
    async fn move_steps(&self, entry: &Entry, dest: Dest) -> Result<MoveOutcome, MoveError> {
        let slug = entry.slug.as_str();
        if self.halted() {
            return Err(MoveError::Halted);
        }
        let Some(source) = self.open_now(entry).map(|open| open.handle.clone()) else { return Err(MoveError::NotOpen) };
        let old_plan = match &dest {
            Dest::Plan(from) => from.clone(),
            Dest::Placement | Dest::Named(_) | Dest::Binary(_) => None,
        };
        let to_binary = match &dest {
            Dest::Binary(to) => Some(to.clone()),
            Dest::Placement | Dest::Named(_) | Dest::Plan(_) => None,
        };
        let choice = match dest {
            // The target has another key: no shard of it is the source.
            Dest::Plan(_) | Dest::Binary(_) => ShardChoice::Any,
            Dest::Placement => ShardChoice::Except(source.generation),
            Dest::Named(name) if name == source.name => return Err(MoveError::SameShard),
            Dest::Named(name) if !self.placement.runs(&name) => return Err(MoveError::UnknownShard),
            Dest::Named(name) => ShardChoice::Named(name),
        };
        let row = match self.store.org_by_slug(slug).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(MoveError::NotOpen),
            Err(error) => return Err(MoveError::Store(error.code().to_string())),
        };
        // A named shard must take the org (its key, its kind of shard, room) before the row and before read-only.
        if let ShardChoice::Named(name) = &choice {
            let shared = self.settings.plans.get(&row.plan).map(|plan| plan.shared);
            if !shared.is_some_and(|shared| self.placement.fits(name, &row, shared)) {
                return Err(MoveError::WrongShard);
            }
        }
        match self.store.has_open_operation(&row.id).await {
            Ok(false) => {}
            Ok(true) => return Err(MoveError::Busy),
            Err(error) => return Err(MoveError::Store(error.code().to_string())),
        }
        // Checklist 23: the row comes before read-only goes on.
        let id = self
            .store
            .start_operation(&row.id, MOVE_KIND, self.timer.now_ms())
            .await
            .map_err(|error| MoveError::Store(error.code().to_string()))?;
        let Some(open) = self.begin_move(entry) else {
            self.end_move(slug, id, MOVE_FAILED, "the org closed before the move began").await;
            return Err(MoveError::NotOpen);
        };
        tracing::info!(org = %slug, shard = %source.name, "the org moves");
        let client = source.client(Arc::clone(&self.timer));
        let on = client.read_only(slug, true).await;
        let snapshot = match &on {
            Ok(_) => client.snapshot(slug, &self.org_dir(slug).join(SNAPSHOT_DIR)).await,
            Err(error) => Err(error.clone()),
        };
        let files = match snapshot {
            Ok(answer) => answer.files,
            Err(error) => {
                tracing::warn!(org = %slug, shard = %source.name, error = %error, "a step of the move before the close failed; the org stays in its shard");
                let refused = matches!(on, Err(ShardRefusal::Refused { .. }));
                return self.keep_old(entry, open, id, refused).await;
            }
        };
        self.wait_drained(entry).await;
        open.stop_events();
        self.close_source(entry, &open, id).await?;
        drop(open);
        // A failed give back has its line, and the org is pending: the keep of the snapshot gives the directory back
        // first.
        let _ = self.release(slug, &source).await;
        // The row still names the build before the move (the open in T builds the new plan); the plan of a plan change
        // is the new one already, so the note takes the plan before it. Only a plan change has plans in its note (R1):
        // the plan of a change of the operator during the move stays.
        let mut note = ClosedNote {
            files,
            build: row.build_key.clone(),
            hash: row.inputs_hash.clone(),
            plan: old_plan.map(|before| PlanChange { before, applied: row.plan.clone() }),
            binary: to_binary.clone().map(|to| BinaryChange { to, trees: Vec::new() }),
        };
        if let Err(error) = self.keep_snapshot(slug, id, &mut note).await {
            entry.set(Route::Closed);
            tracing::error!(org = %slug, error = %error, "the snapshot of the moving org was not kept after the close; the org stays closed with the data of its close, and its next request opens it");
            self.end_move(slug, id, MOVE_FAILED, "the snapshot was not kept").await;
            return Err(MoveError::SnapshotNotKept);
        }
        // The open in T has the new binary; `orgs.binary` gets it only with the end `done` (9-3 ruling 30).
        entry.state().move_binary = to_binary.clone();
        let opened = self.open_locked(entry, Opener::OwnOperation, &choice).await;
        entry.state().move_binary = None;
        match opened {
            Ok(parts) => {
                let shard = parts.handle.name.clone();
                if !self.end_then_open_with(entry, parts, id, MOVE_DONE, "", to_binary.as_ref()).await {
                    return Err(MoveError::Store("the end of the move was not written".to_string()));
                }
                self.remove_snapshot(slug, id).await;
                tracing::info!(org = %slug, from = %source.name, to = %shard, "the org moved");
                Ok(MoveOutcome::Done)
            }
            Err(error) => {
                tracing::warn!(org = %slug, error = %error, "the open of the moving org in its target failed; its snapshot is written back, and it opens again in a shard of its key");
                self.revert(entry, id, &note).await
            }
        }
    }

    /// Step 6 of ruling 24: the directory of the org is with the router's uid (a failed give back is given back now),
    /// the snapshot goes to [`snapshot_dir`], and the row becomes [`MOVE_CLOSED`] with the note `note`. A stop before the
    /// new state leaves the row `started`: the data is then that of the close, and nothing is restored.
    async fn keep_snapshot(&self, slug: &str, id: i64, note: &mut ClosedNote) -> Result<(), String> {
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|error| format!("the give back: {error}"))?;
        }
        let (root, owned, bound) = (self.settings.root.clone(), slug.to_string(), crate::packages::copy_bound(&self.settings));
        let files = note.files.clone();
        ferrobase_spawn::spawn_blocking(move || keep_snapshot_files(&root, &owned, id, &files, bound))
            .await
            .map_err(|error| format!("the move of the snapshot stopped: {error}"))?
            .map_err(|error| format!("the move of the snapshot: {error}"))?;
        // Ruling 28 (b): a move to another binary copies `files/` and `packages/` too, before the open in T.
        if let Some(change) = note.binary.as_mut() {
            let (data, deploy) = (self.org_dir(slug).join("data"), deploy_dir(&self.settings.root, slug));
            let prefix = format!("move-{id}");
            change.trees = ferrobase_spawn::spawn_blocking(move || copy_trees(&data, &deploy, &prefix, bound))
                .await
                .map_err(|error| format!("the copy of the trees stopped: {error}"))?
                .map_err(|error| format!("the copy of the trees: {error}"))?;
        }
        let detail = serde_json::to_string(note).map_err(|error| format!("the note: {error}"))?;
        self.store.set_operation_step(id, MOVE_CLOSED, &detail).await.map_err(|error| format!("the row: {error}"))
    }

    /// The open in the target failed (ruling 24): the snapshot is written back and the org opens again in a shard of
    /// its key; the row ends `reverted`. When that fails, the org is unavailable: the route is closed, the row stays
    /// `restoring` (each request gets `Unavailable`), and one `error` line names the step (checklist 34).
    async fn revert(&self, entry: &Entry, id: i64, note: &ClosedNote) -> Result<MoveOutcome, MoveError> {
        match self.restore_and_open(entry, id, note).await {
            Ok(parts) => {
                if self.end_then_open(entry, parts, id, MOVE_REVERTED, "the open in the target failed").await {
                    Ok(MoveOutcome::Reverted)
                } else {
                    Err(MoveError::Unavailable)
                }
            }
            Err(step) => {
                self.unavailable(entry, &step);
                Err(MoveError::Unavailable)
            }
        }
    }

    /// The org of `entry` is unavailable after the failed step `step` of its restore: its route is closed and its row
    /// stays `restoring`, so each open of a request is refused until a restore ends. One `error` line.
    fn unavailable(&self, entry: &Entry, step: &str) {
        entry.set(Route::Closed);
        tracing::error!(org = %entry.slug, step = %step, "the moving org did not open again after the failed open in its target; it is unavailable until its restore ends (the start of the router and the retry of restores try it again)");
    }

    /// The restore of the snapshot of the move `id` and the open of the org of `entry` in a shard of its key (ruling 24,
    /// carry 6): the row becomes `restoring` before the first write; a shard that still holds the org (an open with no
    /// answer) closes it first and the directory comes back to the router's uid, so no shard writes while the restore
    /// writes. Gives the open, or the failed step.
    async fn restore_and_open(&self, entry: &Entry, id: i64, note: &ClosedNote) -> Result<OpenParts, String> {
        let slug = entry.slug.as_str();
        self.store.set_operation_state(id, OPERATION_RESTORING).await.map_err(|error| format!("the row: {error}"))?;
        self.free_holder(slug).await.map_err(|error| format!("a shard holds the org: {error}"))?;
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|error| format!("the give back: {error}"))?;
        }
        let (org, snapshot, files) = (self.org_dir(slug), snapshot_dir(&self.settings.root, slug, id), note.files.clone());
        let trees = note.binary.as_ref().map(|change| change.trees.clone());
        let (deploy, prefix) = (deploy_dir(&self.settings.root, slug), format!("move-{id}"));
        ferrobase_spawn::spawn_blocking(move || {
            restore_snapshot(&org, &snapshot, &files)?;
            match trees {
                Some(trees) => restore_trees(&org.join("data"), &deploy, &prefix, &trees),
                None => Ok(()),
            }
        })
        .await
        .map_err(|error| format!("the restore stopped: {error}"))?
        .map_err(|error| format!("the restore: {error}"))?;
        self.put_back(slug, id, note).await?;
        // The row names the old build: the shard that the placement picks has the old key (ruling 24).
        self.open_locked(entry, Opener::OwnOperation, &ShardChoice::Any).await.map_err(|error| format!("the open: {error}"))
    }

    /// Ruling 24: the restored data opens with the plan and the build of the org before the move (the note `note` of
    /// the move `id`). A plan change of `--now` changed the plan before the move, and the open in T built the new plan:
    /// the row gets the old plan (with a `plan` event) and the old build again. The old plan goes back only while the
    /// row still has the plan of the move (a compare and set, R1): a later change of the operator stays, and so does
    /// the plan of a move that is no plan change. When the sweep of the builds deleted the old build, the open builds
    /// the plan of the row (one `warn` line).
    async fn put_back(&self, slug: &str, id: i64, note: &ClosedNote) -> Result<(), String> {
        if let Some(change) = note.plan.as_ref().filter(|change| change.before != change.applied) {
            let detail = json!({ "plan": change.before, "from": change.applied, "move": id, "reverted": true }).to_string();
            let changed = self
                .store
                .change_plan_if(slug, &change.applied, &change.before, self.timer.now_ms(), &detail)
                .await
                .map_err(|error| format!("the old plan: {error}"))?;
            if changed {
                tracing::warn!(org = %slug, plan = %change.before, from = %change.applied, "the org has its plan before the move again");
            }
        }
        let row = match self.store.org_by_slug(slug).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err("the org has no row".to_string()),
            Err(error) => return Err(format!("the row of the org: {error}")),
        };
        // A row with the old plan and no change now is a retry after a run that put it back: nothing changed it since.
        if let Some(change) = note.plan.as_ref().filter(|change| change.before != change.applied && row.plan != change.before) {
            tracing::info!(org = %slug, plan = %change.before, "the plan of the org changed after the move began, so the revert keeps that plan");
        }
        let (Some(key), Some(hash)) = (note.build.as_deref(), note.hash.as_deref()) else { return Ok(()) };
        if row.build_key.as_deref() == Some(key) && row.inputs_hash.as_deref() == Some(hash) {
            return Ok(());
        }
        match self.builds.restore_build(slug, key, hash).await {
            Ok(true) => Ok(()),
            Ok(false) => {
                tracing::warn!(org = %slug, build = %key, "the build of the org before the move was deleted; the open builds its old plan again");
                Ok(())
            }
            Err(error) => Err(format!("the old build: {}", error.code())),
        }
    }

    /// Ends the move row `id` with `state` and `note`, and only then opens the route with `parts`: a stop between the
    /// two never restores an org that served requests. When the end is not written, the org closes in its shard (it
    /// served no request), its route is closed, and the row keeps its state for the next resume. True when it opened.
    async fn end_then_open(&self, entry: &Entry, parts: OpenParts, id: i64, state: &str, note: &str) -> bool {
        self.end_then_open_with(entry, parts, id, state, note, None).await
    }

    /// [`Inner::end_then_open`] that sets `orgs.binary` to `binary` with the end (a move to another binary), when given.
    pub(super) async fn end_then_open_with(
        &self,
        entry: &Entry,
        parts: OpenParts,
        id: i64,
        state: &str,
        note: &str,
        binary: Option<&Option<String>>,
    ) -> bool {
        let slug = entry.slug.as_str();
        if self.end_move_with(slug, id, state, note, binary).await {
            self.set_open(entry, parts);
            return true;
        }
        let handle = parts.handle.clone();
        drop(parts);
        match self.close_in(slug, &handle).await {
            Ok(_) => {
                // A failed give back has its line and keeps the slot taken.
                let _ = self.release(slug, &handle).await;
            }
            Err(error) => {
                tracing::error!(org = %slug, shard = %handle.name, error = %error, "the shard did not close the org; it holds the org until a later close or its end");
                self.placement.failed(slug);
            }
        }
        entry.set(Route::Closed);
        false
    }

    /// [`Lifecycle::sweep_snapshots`] of the slug `only` (the end of a move of that org), or of each slug.
    pub(super) async fn sweep_snapshots_in(&self, only: Option<String>) -> usize {
        let now = self.timer.now_ms();
        // R5: the highest id comes before the list, so each listed entry of an id up to it had its row before the list.
        let highest = match self.store.highest_operation().await {
            Ok(highest) => highest,
            Err(error) => {
                tracing::warn!(error = %error, "the store cannot read the highest id of the operations; the next sweep tries again");
                return 0;
            }
        };
        // The snapshot of a reverted move and the copy of a reverted upgrade stay [`SNAPSHOT_KEEP`]; the copy of an
        // upgrade that waits for its first open stays until that open (9-3 ruling 31).
        let since = now.saturating_sub(ms(SNAPSHOT_KEEP));
        let kept = match self.kept_entries(since).await {
            Ok(kept) => kept,
            Err(error) => {
                tracing::warn!(error = %error, "the store cannot read the moves whose snapshots stay; the next sweep tries again");
                return 0;
            }
        };
        let (root, unremovable) = (self.settings.root.clone(), self.unremovable.lock().unwrap_or_else(PoisonError::into_inner).clone());
        let listed = ferrobase_spawn::spawn_blocking(move || {
            list_snapshots(&root, only.as_deref(), &SweepSkip { kept: &kept, highest, unremovable: &unremovable })
        });
        let found = match listed.await {
            Ok(Ok(found)) => found,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "the snapshots of the moves cannot be read; the next sweep tries again");
                return 0;
            }
            Err(error) => {
                tracing::warn!(error = %error, "the read of the snapshots of the moves stopped; the next sweep tries again");
                return 0;
            }
        };
        let mut removed = 0;
        for found in found {
            // The row is read again: a move can start or end after the read of the kept moves.
            let operation = match self.store.operation(found.id).await {
                Ok(operation) => operation.filter(|operation| operation.kind == found.kind),
                Err(error) => {
                    tracing::warn!(error = %error, "the store cannot read the row of a move snapshot; the next sweep tries again");
                    return removed;
                }
            };
            let reason = match operation {
                None => "no operation row of its kind names it",
                Some(operation) => match operation.ended_at {
                    None => continue,
                    Some(_) if found.part => "the copy of an ended operation",
                    Some(_) if found.kind != MOVE_KIND && operation.state == super::upgrade::UPGRADE_COPIED => continue,
                    Some(_) if operation.state != MOVE_REVERTED => "the operation did not end reverted",
                    Some(ended) if now >= ended.saturating_add(ms(SNAPSHOT_KEEP)) => "the keep time of the revert is over",
                    Some(_) => continue,
                },
            };
            let (root, entry) = (self.settings.root.clone(), found.clone());
            let gone = ferrobase_spawn::spawn_blocking(move || remove_deploy_entry(&root, &entry.slug, &entry.name)).await;
            match gone {
                Ok(Ok(())) => {
                    tracing::info!(org = %found.slug, entry = %found.name, reason, "the sweep removed a snapshot of a move");
                    removed += 1;
                }
                Ok(Err(error)) => {
                    // R5: the entry does not hold a place of the next sweeps; one line.
                    self.unremovable.lock().unwrap_or_else(PoisonError::into_inner).insert((found.slug.clone(), found.name.clone()));
                    tracing::warn!(org = %found.slug, entry = %found.name, error = %error, "a snapshot of a move cannot be removed; the sweeps skip it until the next start of the router");
                }
                Err(error) => {
                    tracing::warn!(org = %found.slug, entry = %found.name, error = %error, "the remove of a snapshot of a move stopped; the next sweep tries again");
                }
            }
        }
        removed
    }

    /// The ids of the operations whose entries below `control/deploy/` the sweep keeps: each move and pre-open copy with
    /// no end, each that ended `reverted` after `since`, and each pre-open copy that waits for its first open.
    async fn kept_entries(&self, since: i64) -> Result<BTreeSet<i64>, crate::store::StoreError> {
        let mut kept = self.store.kept_operations(MOVE_KIND, MOVE_REVERTED, since).await?;
        kept.extend(self.store.kept_operations(super::UPGRADE_COPY_KIND, MOVE_REVERTED, since).await?);
        kept.extend(self.store.kept_operations(super::UPGRADE_COPY_KIND, super::upgrade::UPGRADE_COPIED, i64::MIN).await?);
        Ok(kept)
    }

    /// Removes the snapshot of the move `id` of `slug` and its cut copy; true when they are gone. A failure has one
    /// `warn` line (the sweep tries again).
    pub(super) async fn remove_snapshot(&self, slug: &str, id: i64) -> bool {
        let (root, owned) = (self.settings.root.clone(), slug.to_string());
        let removed = ferrobase_spawn::spawn_blocking(move || remove_snapshot_files(&root, &owned, "move", id)).await;
        let error = match removed {
            Ok(Ok(())) => return true,
            Ok(Err(error)) => error.to_string(),
            Err(error) => error.to_string(),
        };
        tracing::warn!(org = %slug, operation = id, error = %error, "the snapshot of a move cannot be removed; the sweep tries again");
        false
    }

    /// The work of [`Lifecycle::resolve_move`] under the org lock of `entry`.
    async fn resolve_move_locked(&self, entry: &Entry, id: i64) {
        let slug = entry.slug.as_str();
        // The row is read again under the lock: the start and the retry of restores can both come.
        let operation = match self.store.operation(id).await {
            Ok(Some(operation)) if operation.ended_at.is_none() && operation.kind == MOVE_KIND => operation,
            Ok(_) => return,
            Err(error) => {
                tracing::error!(org = %slug, operation = id, error = %error, "the store cannot read a cut move; the next start tries again");
                return;
            }
        };
        let open = self.open_now(entry);
        match operation.state.as_str() {
            OPERATION_STARTED => {
                if let Some(open) = open {
                    let client = open.handle.client(Arc::clone(&self.timer));
                    if let Err(error) = client.read_only(slug, false).await {
                        tracing::error!(org = %slug, shard = %open.handle.name, error = %error, "read-only of a cut move did not go off; the org is closed in its shard");
                        self.close_open(entry, &open).await;
                    }
                }
                if self.end_move(slug, id, MOVE_KEPT_OLD, "the router stopped before the close; the data did not change").await {
                    tracing::warn!(org = %slug, operation = id, "a move that a stop cut before the close ended with no change");
                    // A snapshot that the stop left after its move below `control/deploy/` goes.
                    self.remove_snapshot(slug, id).await;
                }
            }
            MOVE_CLOSED | OPERATION_RESTORING if open.is_some() => {
                // The org opened after the close, and the end of the row was not written.
                let (state, note) = match operation.state.as_str() {
                    MOVE_CLOSED => (MOVE_DONE, "the org opened in the target"),
                    _ => (MOVE_REVERTED, "the org opened again after the restore"),
                };
                // A move to another binary that is done gives the org its binary with the end (9-3 ruling 30).
                let to = operation
                    .detail
                    .as_deref()
                    .and_then(|detail| ferrobase_json::from_str::<ClosedNote>(detail).ok())
                    .and_then(|note| note.binary)
                    .map(|change| change.to)
                    .filter(|_| state == MOVE_DONE);
                if self.end_move_with(slug, id, state, note, to.as_ref()).await && state == MOVE_DONE {
                    self.remove_snapshot(slug, id).await;
                }
            }
            MOVE_CLOSED | OPERATION_RESTORING => {
                let Some(note) = operation.detail.as_deref().and_then(|detail| ferrobase_json::from_str::<ClosedNote>(detail).ok()) else {
                    entry.set(Route::Closed);
                    // R6: one line for the row, not one at each retry of the restores.
                    if !self.bad_notes.lock().unwrap_or_else(PoisonError::into_inner).insert(id) {
                        return;
                    }
                    let snapshot = snapshot_dir(&self.settings.root, slug, id);
                    tracing::error!(
                        org = %slug,
                        operation = id,
                        snapshot = %snapshot.display(),
                        "a cut move has no list of the files of its snapshot, so the router does not restore it, and the org stays unavailable; the operator stops the router, writes the database files of the org (orgs/{slug}/data/db/) back by hand from the snapshot move-{id} or from a backup, ends the operation {id} in router.sqlite, and starts the router"
                    );
                    return;
                };
                match self.restore_and_open(entry, id, &note).await {
                    Ok(parts) => {
                        if self.end_then_open(entry, parts, id, MOVE_REVERTED, "the router stopped during the move").await {
                            tracing::warn!(org = %slug, operation = id, "a move that a stop cut after the close was restored, and the org is open again");
                        }
                    }
                    Err(step) => self.unavailable(entry, &step),
                }
            }
            other => {
                tracing::error!(org = %slug, operation = id, state = %other, "a cut move has a state that the router does not know; it stays");
            }
        }
    }

    /// The org stays in its shard after a failed step before the close: read-only goes off again and the route is open
    /// again. When read-only does not go off (and it may be on: the first step was not refused), the org is closed in
    /// its shard, so that its next open is writable.
    async fn keep_old(&self, entry: &Entry, open: Arc<OpenOrg>, id: i64, on_refused: bool) -> Result<MoveOutcome, MoveError> {
        let slug = entry.slug.as_str();
        let client = open.handle.client(Arc::clone(&self.timer));
        match client.read_only(slug, false).await {
            Ok(_) => {}
            Err(error) if !on_refused => {
                tracing::error!(org = %slug, shard = %open.handle.name, error = %error, "read-only did not go off after a failed move; the org is closed in its shard");
                self.close_open(entry, &open).await;
                self.end_move(slug, id, MOVE_FAILED, "read-only did not go off").await;
                return Err(MoveError::ReadOnlyStuck);
            }
            Err(error) => {
                tracing::info!(org = %slug, error = %error, "read-only was refused, and its off was refused too");
            }
        }
        entry.set(Route::Open(open));
        self.end_move(slug, id, MOVE_KEPT_OLD, "a step before the close failed").await;
        Ok(MoveOutcome::KeptOld)
    }

    /// Closes the open org `open` of `entry` in its shard, whose read-only may still be on, so that its next open is
    /// writable. The route is closed after it. A close that the shard refuses has one `error` line, and the shard holds
    /// the org until a later close or its end.
    async fn close_open(&self, entry: &Entry, open: &OpenOrg) {
        let slug = entry.slug.as_str();
        open.stop_events();
        entry.set(Route::Closing);
        let closed = self.close_in(slug, &open.handle).await;
        entry.set(Route::Closed);
        match closed {
            Ok(closed) => {
                self.event(&open.id, close_kind(&closed), Some(&open.handle.name)).await;
                // A failed give back has its line and keeps the slot taken.
                let _ = self.release(slug, &open.handle).await;
            }
            Err(error) => {
                tracing::error!(org = %slug, shard = %open.handle.name, error = %error, "the shard did not close the org; it holds the org until a later close or its end");
                self.placement.failed(slug);
            }
        }
    }

    /// Waits until no request is in flight to the org of `entry` (checklist 3), at most [`DRAIN`] on the router's timer.
    async fn wait_drained(&self, entry: &Entry) {
        if entry.state().requests == 0 {
            return;
        }
        let bound = self.timer.sleep(DRAIN);
        tokio::pin!(bound);
        loop {
            let drained = entry.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            let requests = entry.state().requests;
            if requests == 0 {
                return;
            }
            tokio::select! {
                () = &mut drained => {}
                () = &mut bound => {
                    tracing::info!(org = %entry.slug, requests, "requests to the moving org are still in flight after the drain; the close goes on");
                    return;
                }
            }
        }
    }

    /// The close of the moving org `open` in its source shard (checklist 2). `Ok` when the shard answered the close or
    /// ended; then the target may open. A close that the shard refused, or a close with no answer and no end of the
    /// shard in [`END_WAIT`], leaves the org with the shard: the route is closed and the row ends `failed`.
    async fn close_source(&self, entry: &Entry, open: &OpenOrg, id: i64) -> Result<(), MoveError> {
        let slug = entry.slug.as_str();
        let source = &open.handle;
        let error = match self.close_in(slug, source).await {
            Ok(closed) => {
                self.event(&open.id, close_kind(&closed), Some(&source.name)).await;
                return Ok(());
            }
            Err(error) => error,
        };
        if let ShardRefusal::Refused { code, .. } = &error {
            tracing::error!(org = %slug, shard = %source.name, code = %code, "the source shard refused the close of the moving org; it holds the org");
            let code = code.clone();
            return Err(self.left_with_source(entry, id, MoveError::CloseRefused(code)).await);
        }
        tracing::warn!(org = %slug, shard = %source.name, error = %error, "the close of the moving org has no answer; the move waits for the end of the source shard");
        let wait = self.timer.sleep(END_WAIT);
        tokio::select! {
            biased;
            exit = source.ended() => {
                self.event(&open.id, end_kind(&exit), Some(&source.name)).await;
                Ok(())
            }
            () = wait => {
                tracing::error!(org = %slug, shard = %source.name, "the source shard did not answer the close and did not end; it holds the org");
                Err(self.left_with_source(entry, id, MoveError::SourceHolds).await)
            }
        }
    }

    /// The org stays with its source shard after a failed close: the route is closed, the failure counts for its
    /// back-off (M6), and the row ends `failed`. Gives `error`.
    async fn left_with_source(&self, entry: &Entry, id: i64, error: MoveError) -> MoveError {
        entry.set(Route::Closed);
        self.placement.failed(&entry.slug);
        self.end_move(&entry.slug, id, MOVE_FAILED, error.code()).await;
        error
    }

    /// Ends the move row `id` of `slug` with `state` and the note `note` (none when empty); a failure has its line. True
    /// when the end is written.
    async fn end_move(&self, slug: &str, id: i64, state: &str, note: &str) -> bool {
        self.end_move_with(slug, id, state, note, None).await
    }

    /// [`Inner::end_move`] that sets `orgs.binary` to `binary` in the same transaction, when given (9-3 ruling 30).
    async fn end_move_with(&self, slug: &str, id: i64, state: &str, note: &str, binary: Option<&Option<String>>) -> bool {
        let detail = (!note.is_empty()).then(|| json!({ "note": note }).to_string());
        let now = self.timer.now_ms();
        let ended = match binary {
            Some(binary) => self.store.end_operation_with_binary(id, state, now, detail.as_deref(), binary.as_deref()).await,
            None => self.store.end_operation(id, state, now, detail.as_deref()).await,
        };
        match ended {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(org = %slug, operation = id, state, error = %error, "the end of a move cannot be written; the org does not open until it is");
                false
            }
        }
    }
}

/// The kind of the event of a close of a moving org.
fn close_kind(closed: &Closed) -> &'static str {
    match closed {
        Closed::Done => "close",
        Closed::Ended(exit) => end_kind(exit),
    }
}

#[cfg(test)]
mod tests {
    use super::strip_unlisted_racing;
    use crate::{fsat, private_temp::private_tempdir};

    /// A name that goes between the list and the check is no error: a listed database file and another file that are
    /// gone leave the strip done. Twin: the files that stay are the listed ones.
    #[test]
    fn a_name_that_goes_after_the_list_is_no_error() {
        let dir = private_tempdir("strip").unwrap();
        for name in ["data.sqlite", "logs.sqlite", "extra"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let fd = fsat::open_dir_path(dir.path()).unwrap();
        let listed = ["data.sqlite".to_string(), "logs.sqlite".to_string()];
        let stripped = strip_unlisted_racing(&fd, &listed, &mut || {
            for name in ["logs.sqlite", "extra"] {
                let _ = std::fs::remove_file(dir.path().join(name));
            }
        });
        assert!(stripped.is_ok(), "{stripped:?}");
        assert!(dir.path().join("data.sqlite").is_file());
    }
}
