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
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use ferrobase_sync::time::{Every, TimerError, every};
use nix::{fcntl::OFlag, sys::stat::Mode};
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;

use super::{Closed, DRAIN, Entry, Inner, LifeEvent, Lifecycle, OpenOrg, OpenParts, Opener, Route, end_kind};
use crate::{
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
        if fsat::facts_of(&fd)?.kind != fsat::Kind::File {
            return Err(refuse(format!("{name:?} of the snapshot changed its kind")));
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
fn keep_snapshot_files(root: &std::path::Path, slug: &str, id: i64, bound: u64) -> std::io::Result<()> {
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
            crate::packages::copy_data(&tmp_path.join("move"), &snapshot_dir(root, slug, id), bound)?;
            fsat::remove_tree(&tmp, source)?;
        }
        Err(errno) => return Err(fsat::io_error(errno)),
    }
    let moved = fsat::open_dir(&slug_dir, os_name)?;
    fsat::chmod_fd(&moved, 0o700)?;
    std::fs::File::from(moved).sync_all()?;
    std::fs::File::from(slug_dir).sync_all()?;
    std::fs::File::from(deploy).sync_all()?;
    std::fs::File::from(control).sync_all()?;
    std::fs::File::from(tmp).sync_all()
}

/// Removes the snapshot directory of the move `id` of `slug`, with no follow of a link; an absent one is no error.
///
/// # Errors
///
/// The error of the system.
fn remove_snapshot_files(root: &std::path::Path, slug: &str, id: i64) -> std::io::Result<()> {
    let slug_path = root.join("control").join("deploy").join(slug);
    match std::fs::symlink_metadata(&slug_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let slug_dir = fsat::open_dir_path(&slug_path)?;
    fsat::remove_tree(&slug_dir, std::ffi::OsStr::new(&format!("move-{id}")))?;
    std::fs::File::from(slug_dir).sync_all()
}

/// The snapshot directories below `control/deploy/`, as (slug, move id), at most [`SWEEP_MOST`]; each directory is read
/// in batches of at most `LIST_BATCH` names.
///
/// # Errors
///
/// The error of the system.
fn list_snapshots(root: &std::path::Path) -> std::io::Result<Vec<(String, i64)>> {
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
        if found.len() >= SWEEP_MOST || fsat::facts_at(&deploy, fsat::os(&slug))?.map(|facts| facts.kind) != Some(fsat::Kind::Dir) {
            return Ok(());
        }
        let Ok(text) = slug.to_str().map(str::to_string) else { return Ok(()) };
        let dir = fsat::open_dir(&deploy, fsat::os(&slug))?;
        fsat::for_each_name(&dir, None, |entry| -> std::io::Result<()> {
            let id = entry.to_str().ok().and_then(|name| name.strip_prefix("move-")).and_then(|id| id.parse::<i64>().ok());
            if let Some(id) = id
                && found.len() < SWEEP_MOST
                && fsat::facts_at(&dir, fsat::os(&entry))?.map(|facts| facts.kind) == Some(fsat::Kind::Dir)
            {
                found.push((text.clone(), id));
            }
            Ok(())
        })
    })?;
    Ok(found)
}

/// The note of a move row after the close in the source (state [`MOVE_CLOSED`], then `restoring`): the files of the
/// snapshot, which the restore writes back, and the build of the org before the move.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ClosedNote {
    files: Vec<String>,
    build: Option<String>,
    hash: Option<String>,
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
}

/// Where a move takes an org, inside the lifecycle.
#[derive(Debug, Clone)]
pub(super) enum Dest {
    /// [`Target::Placement`].
    Placement,
    /// [`Target::Shard`].
    Named(String),
    /// Each shard of the key, also the source (a plan change: it applies the new plan, not a new place).
    Any,
}

impl From<Target> for Dest {
    fn from(target: Target) -> Dest {
        match target {
            Target::Placement => Dest::Placement,
            Target::Shard(name) => Dest::Named(name),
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

    /// Deletes each snapshot of a move whose time is over (ruling 24): the snapshot of a move that ended `reverted`
    /// [`SNAPSHOT_KEEP`] after its end, and at once the snapshot of a move that ended in another state (a stop of the
    /// router or a failed delete left it). A snapshot of a move with no end stays. Gives the count of deleted snapshots.
    /// A failure has one `warn` line; the next sweep tries again.
    pub async fn sweep_snapshots(&self) -> usize {
        let inner = &self.inner;
        let root = inner.settings.root.clone();
        let found = match ferrobase_spawn::spawn_blocking(move || list_snapshots(&root)).await {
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
        let now = inner.timer.now_ms();
        let mut removed = 0;
        for (slug, id) in found {
            let operation = match inner.store.operation(id).await {
                Ok(Some(operation)) => operation,
                // No row of the router names it: it is not deleted.
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(error = %error, "the store cannot read the row of a move snapshot; the next sweep tries again");
                    return removed;
                }
            };
            let Some(ended) = operation.ended_at.filter(|_| operation.kind == MOVE_KIND) else { continue };
            let due = operation.state != MOVE_REVERTED || now >= ended.saturating_add(ms(SNAPSHOT_KEEP));
            if due && inner.remove_snapshot(&slug, id).await {
                removed += 1;
            }
        }
        removed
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

    /// The move of the org of `entry` to `dest`; the caller holds a place of the moves and the org lock.
    pub(super) async fn move_locked(&self, entry: &Entry, dest: Dest) -> Result<MoveOutcome, MoveError> {
        let slug = entry.slug.as_str();
        if self.halted() {
            return Err(MoveError::Halted);
        }
        let Some(source) = self.open_now(entry).map(|open| open.handle.clone()) else { return Err(MoveError::NotOpen) };
        let choice = match dest {
            Dest::Any => ShardChoice::Any,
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
        let note = ClosedNote { files, build: row.build_key.clone(), hash: row.inputs_hash.clone() };
        if let Err(error) = self.keep_snapshot(slug, id, &note).await {
            entry.set(Route::Closed);
            tracing::error!(org = %slug, error = %error, "the snapshot of the moving org was not kept after the close; the org stays closed with the data of its close, and its next request opens it");
            self.end_move(slug, id, MOVE_FAILED, "the snapshot was not kept").await;
            return Err(MoveError::SnapshotNotKept);
        }
        match self.open_locked(entry, Opener::OwnOperation, &choice).await {
            Ok(parts) => {
                let shard = parts.handle.name.clone();
                if !self.end_then_open(entry, parts, id, MOVE_DONE, "").await {
                    return Err(MoveError::Store("the end of the move was not written".to_string()));
                }
                self.remove_snapshot(slug, id).await;
                tracing::info!(org = %slug, from = %source.name, to = %shard, "the org moved");
                Ok(MoveOutcome::Done)
            }
            Err(error) => {
                tracing::warn!(org = %slug, error = %error, "the open of the moving org in its target failed; its snapshot is written back, and it opens again in a shard of its key");
                self.revert(entry, id, &note.files).await
            }
        }
    }

    /// Step 6 of ruling 24: the directory of the org is with the router's uid (a failed give back is given back now),
    /// the snapshot goes to [`snapshot_dir`], and the row becomes [`MOVE_CLOSED`] with the note `note`. A stop before the
    /// new state leaves the row `started`: the data is then that of the close, and nothing is restored.
    async fn keep_snapshot(&self, slug: &str, id: i64, note: &ClosedNote) -> Result<(), String> {
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|error| format!("the give back: {error}"))?;
        }
        let (root, owned, bound) = (self.settings.root.clone(), slug.to_string(), crate::packages::copy_bound(&self.settings));
        ferrobase_spawn::spawn_blocking(move || keep_snapshot_files(&root, &owned, id, bound))
            .await
            .map_err(|error| format!("the move of the snapshot stopped: {error}"))?
            .map_err(|error| format!("the move of the snapshot: {error}"))?;
        let detail = serde_json::to_string(note).map_err(|error| format!("the note: {error}"))?;
        self.store.set_operation_step(id, MOVE_CLOSED, &detail).await.map_err(|error| format!("the row: {error}"))
    }

    /// The open in the target failed (ruling 24): the snapshot is written back and the org opens again in a shard of
    /// its key; the row ends `reverted`. When that fails, the org is unavailable: the route is closed, the row stays
    /// `restoring` (each request gets `Unavailable`), and one `error` line names the step (checklist 34).
    async fn revert(&self, entry: &Entry, id: i64, files: &[String]) -> Result<MoveOutcome, MoveError> {
        match self.restore_and_open(entry, id, files).await {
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
    async fn restore_and_open(&self, entry: &Entry, id: i64, files: &[String]) -> Result<OpenParts, String> {
        let slug = entry.slug.as_str();
        self.store.set_operation_state(id, OPERATION_RESTORING).await.map_err(|error| format!("the row: {error}"))?;
        self.free_holder(slug).await.map_err(|error| format!("a shard holds the org: {error}"))?;
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|error| format!("the give back: {error}"))?;
        }
        let (org, snapshot, files) = (self.org_dir(slug), snapshot_dir(&self.settings.root, slug, id), files.to_vec());
        ferrobase_spawn::spawn_blocking(move || restore_snapshot(&org, &snapshot, &files))
            .await
            .map_err(|error| format!("the restore stopped: {error}"))?
            .map_err(|error| format!("the restore: {error}"))?;
        self.open_locked(entry, Opener::OwnOperation, &ShardChoice::Any).await.map_err(|error| format!("the open: {error}"))
    }

    /// Ends the move row `id` with `state` and `note`, and only then opens the route with `parts`: a stop between the
    /// two never restores an org that served requests. When the end is not written, the org closes in its shard (it
    /// served no request), its route is closed, and the row keeps its state for the next resume. True when it opened.
    async fn end_then_open(&self, entry: &Entry, parts: OpenParts, id: i64, state: &str, note: &str) -> bool {
        let slug = entry.slug.as_str();
        if self.end_move(slug, id, state, note).await {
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

    /// Removes the snapshot of the move `id` of `slug`; true when it is gone. A failure has one `warn` line (the sweep
    /// tries again).
    pub(super) async fn remove_snapshot(&self, slug: &str, id: i64) -> bool {
        let (root, owned) = (self.settings.root.clone(), slug.to_string());
        let removed = ferrobase_spawn::spawn_blocking(move || remove_snapshot_files(&root, &owned, id)).await;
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
                if self.end_move(slug, id, state, note).await && state == MOVE_DONE {
                    self.remove_snapshot(slug, id).await;
                }
            }
            MOVE_CLOSED | OPERATION_RESTORING => {
                let Some(note) = operation.detail.as_deref().and_then(|detail| serde_json::from_str::<ClosedNote>(detail).ok()) else {
                    entry.set(Route::Closed);
                    tracing::error!(org = %slug, operation = id, "a cut move has no list of the files of its snapshot; the org stays unavailable");
                    return;
                };
                match self.restore_and_open(entry, id, &note.files).await {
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
        let detail = (!note.is_empty()).then(|| json!({ "note": note }).to_string());
        match self.store.end_operation(id, state, self.timer.now_ms(), detail.as_deref()).await {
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
