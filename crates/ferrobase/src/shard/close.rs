//! The close of an org of a shard (plan 9-1, Task 6, ruling 13), and the read-only mode (ruling 14) and the snapshot
//! (ruling 15) of an open org.
//!
//! The close runs in this order: (1) the org is marked closing, so each new HTTP request gets 503 with `Retry-After: 1`;
//! (2) the read-only mode turns on; (3) the close waits up to its drain for the HTTP requests in flight (not the sync
//! sockets and the streams); (4) the instance closes in order, which first closes each sync socket with 1012 ("service
//! restart"), so that its client connects again at once; (5) the slot of the org goes. The other orgs are not touched.
//! The close runs on a task of its own: a caller that goes away does not stop it, and a second caller awaits the same
//! close. A close whose stop fails (`StopError`) quarantines the org and its data directory, and marks the shard failed:
//! the shard then closes the other orgs and exits 70 (ruling 10).
use std::{
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, atomic::AtomicBool},
    time::Duration,
};

use ferrobase_sync::server::CLOSE_SERVICE_RESTART;
use futures_util::FutureExt as _;

use super::{
    Inner, OrgName, OrgSlot, Shard, ShardCode, ShardError,
    protocol::{MAX_DRAIN_MS, SnapshotAnswer},
    slot::{CloseResult, CloseTask, OrgApp},
};

/// The longest time of the hooks of an enter of the read-only mode (the flush of the document rooms, ruling 14). A hook
/// past it fails the enter, and the mode stays as it was.
pub const READ_ONLY_HOOKS_LIMIT: Duration = Duration::from_secs(30);

/// The file of the main database in `<data>/db` (`ferrobase_data::database_file`).
const MAIN_DATABASE: &str = "data.sqlite";

impl Shard {
    /// The app of the open or closing org `org`.
    #[must_use]
    pub fn app(&self, org: &OrgName) -> Option<Arc<OrgApp>> {
        self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).slots.get(org).map(|slot| Arc::clone(slot.app()))
    }

    /// Closes the org `org` in the order of ruling 13, with `drain` (at most 60 s) as the longest wait for its HTTP
    /// requests in flight. A second close of a closing org awaits the same close. The close runs to its end when the
    /// caller goes away.
    ///
    /// # Errors
    ///
    /// `not_open` for an org that is not open; `stop_failed` for a stop that did not end in order: the org and its data
    /// directory are quarantined, and [`Shard::failed`] resolves, so that the shard closes its other orgs and exits 70
    /// (ruling 10).
    pub async fn close(&self, org: &OrgName, drain: Duration) -> Result<(), ShardError> {
        let drain = drain.min(Duration::from_millis(MAX_DRAIN_MS));
        let task = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(slot) = table.slots.get_mut(org) else {
                return Err(ShardError::new(ShardCode::NotOpen, format!("the org {org} is not open")));
            };
            let app = Arc::clone(slot.app());
            *slot = OrgSlot::Closing(Arc::clone(&app));
            Inner::start_close(&self.inner, &app, drain)
        };
        task.await.map_err(|error| ShardError::new(ShardCode::StopFailed, error))
    }

    /// Turns the read-only mode of the open org `org` on or off (ruling 14). The enters and the leaves of one org run one
    /// at a time; the hooks of an enter have [`READ_ONLY_HOOKS_LIMIT`] on the timer of the shard. Gives the sequence
    /// number of the last commit when the mode is on.
    ///
    /// # Errors
    ///
    /// `not_open` for an org that is not open or that closes; `read_only_failed` for a writer that stopped or hooks that
    /// did not end in their limit (the mode is then as it was before).
    pub async fn set_read_only(&self, org: &OrgName, on: bool) -> Result<Option<u64>, ShardError> {
        let app = self.open_app(org)?;
        app.set_read_only(on, self.inner.timer.sleep(READ_ONLY_HOOKS_LIMIT)).await
    }

    /// Writes an online copy of each database of the open org `org` into `dir` with `ferrobase_backup::copy` (ruling 15):
    /// one file for each `*.sqlite` file of `<data>/db`, by name. Only the databases are copied: no secret file of the
    /// data directory (`secret.key`, `secret.key.new`) and no file blob. The mode stays on until the copy ends.
    ///
    /// # Errors
    ///
    /// `not_open`; `not_read_only` when the mode is off; `invalid_request` for a `dir` that is not absolute, not a
    /// directory, a link, not of the user of the shard, not of mode 0700, not empty or on another file system than the
    /// data directory; `snapshot_failed` for a copy that failed (the files that were copied stay in `dir`).
    pub async fn snapshot(&self, org: &OrgName, dir: &Path) -> Result<SnapshotAnswer, ShardError> {
        let app = self.open_app(org)?;
        let data = app.data().to_path_buf();
        let dir = dir.to_path_buf();
        app.with_read_only(|seq| async move {
            let files = ferrobase_log::spawn_blocking(move || copy_databases(&data, &dir))
                .await
                .map_err(|error| ShardError::new(ShardCode::SnapshotFailed, format!("the copy did not end: {error}")))??;
            Ok(SnapshotAnswer { seq, files })
        })
        .await
    }

    /// Resolves when the stop of an org failed or the writer of an org died (ruling 10): the shard must then close its
    /// other orgs and exit 70.
    pub async fn failed(&self) {
        let mut failed = self.inner.failed.subscribe();
        if failed.wait_for(|failed| *failed).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// True after the stop of an org failed or the writer of an org died.
    #[must_use]
    pub fn has_failed(&self) -> bool {
        *self.inner.failed.borrow()
    }

    /// The app of the org `org` while it is open, not closing.
    fn open_app(&self, org: &OrgName) -> Result<Arc<OrgApp>, ShardError> {
        match self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).slots.get(org) {
            Some(OrgSlot::Open(app)) => Ok(Arc::clone(app)),
            Some(OrgSlot::Closing(_)) => Err(ShardError::new(ShardCode::NotOpen, format!("the org {org} closes"))),
            None => Err(ShardError::new(ShardCode::NotOpen, format!("the org {org} is not open"))),
        }
    }
}

impl Inner {
    /// The close of `app` that runs, or a new one with `drain` on a task of its own. The org is marked closing at once.
    pub(super) fn start_close(inner: &Arc<Inner>, app: &Arc<OrgApp>, drain: Duration) -> CloseTask {
        app.mark_closing();
        app.close_task(|| {
            let org = app.name().clone();
            let data = app.data().to_path_buf();
            let failed_inner = Arc::clone(inner);
            // A worker of the shard: detached, as the boot is. The instance closes in its own `org` span.
            let task = ferrobase_log::spawn_detached(Inner::close_org(Arc::clone(inner), Arc::clone(app), drain));
            async move {
                match task.await {
                    Ok(result) => result,
                    Err(error) => {
                        // A close that panicked can leave a live writer: as a failed stop (ruling 10).
                        let what = if error.is_panic() { "panicked" } else { "was cancelled" };
                        tracing::error!(event = "org_stop_failed", %org, "the close of the org {what}");
                        failed_inner.quarantine(&org, data);
                        failed_inner.failed.send_replace(true);
                        Err(format!("the close of the org {org} {what}"))
                    }
                }
            }
            .boxed()
            .shared()
        })
    }

    /// The steps of the close of `app` (ruling 13), then the removal of its slot.
    async fn close_org(inner: Arc<Inner>, app: Arc<OrgApp>, drain: Duration) -> CloseResult {
        let org = app.name().clone();
        tracing::info!(event = "org_closing", %org, drain_ms = drain.as_millis(), "the close of the org starts");
        if let Err(error) = app.enter_for_close(inner.timer.sleep(READ_ONLY_HOOKS_LIMIT)).await {
            tracing::warn!(event = "org_close_read_only_failed", %org, %error, "the close goes on without the read-only mode");
        }
        let mut flight = app.flight();
        let drained = tokio::select! {
            drained = flight.wait_for(|flight| flight.in_flight == 0) => drained.is_ok(),
            () = inner.timer.sleep(drain) => false,
        };
        if !drained {
            tracing::warn!(event = "org_drain_cut", %org, in_flight = app.in_flight(), "the drain ended with requests in flight");
        }
        let stopped = app.stop_instance(CLOSE_SERVICE_RESTART).await;
        inner.check_kept();
        let mut table = inner.table.lock().unwrap_or_else(PoisonError::into_inner);
        if table.slots.get(&org).is_some_and(|slot| Arc::ptr_eq(slot.app(), &app)) {
            table.slots.remove(&org);
        }
        match stopped {
            Ok(()) => {
                drop(table);
                tracing::info!(event = "org_closed", %org, "the org closed in order");
                Ok(())
            }
            Err(error) => {
                // Under the same lock as the removal: no open of the org or its data starts between the two.
                table.quarantined_orgs.insert(org.clone());
                table.quarantined_data.insert(app.data().to_path_buf());
                drop(table);
                tracing::error!(event = "org_stop_failed", %org, %error, "the stop of the org did not end in order; the shard must stop");
                inner.failed.send_replace(true);
                Err(format!("the stop of the org {org} did not end in order: {error}"))
            }
        }
    }

    /// Quarantines the org `org` and its data directory `data` for the life of the process.
    fn quarantine(&self, org: &OrgName, data: PathBuf) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.slots.remove(org);
        table.quarantined_orgs.insert(org.clone());
        table.quarantined_data.insert(data);
    }
}

/// Copies each database of the data directory `data` into `dir` (ruling 15), after the checks of `dir`; gives the names
/// of the files, sorted.
///
/// # Errors
///
/// `invalid_request` for a `dir` that a check refuses; `snapshot_failed` for a copy that failed.
fn copy_databases(data: &Path, dir: &Path) -> Result<Vec<String>, ShardError> {
    check_snapshot_dir(data, dir)?;
    let db = data.join("db");
    let failed = |what: String| ShardError::new(ShardCode::SnapshotFailed, what);
    let entries = std::fs::read_dir(&db).map_err(|error| failed(format!("the directory {} cannot be read: {error}", db.display())))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| failed(format!("the directory {} cannot be read: {error}", db.display())))?;
        let kind = entry.file_type().map_err(|error| failed(format!("a file of {} cannot be read: {error}", db.display())))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // A database is a plain file (the type of the entry, not of a link target); its `-wal` and `-shm` files are part
        // of it, and the copy reads them.
        if kind.is_file() && name.ends_with(".sqlite") {
            names.push(name);
        }
    }
    names.sort();
    let cancel = AtomicBool::new(false);
    for name in &names {
        let source = ferrobase_backup::copy::open_source(&db.join(name))
            .map_err(|error| failed(format!("the database {name} cannot be opened for the copy: {error}")))?;
        let (dest, pacer) = (dir.join(name), &ferrobase_backup::copy::SystemPacer);
        // The main database has the `database_id` of `_meta`, which the copy checks; the other databases (the log
        // database) have no `_meta`.
        let copied = if *name == MAIN_DATABASE {
            ferrobase_backup::copy::copy_database(&source, &dest, &cancel, pacer, None)
        } else {
            ferrobase_backup::copy::copy_database_without_id(&source, &dest, &cancel, pacer)
        };
        copied.map_err(|error| failed(format!("the copy of the database {name} failed: {error}")))?;
    }
    Ok(names)
}

/// Checks the directory of a snapshot (ruling 15): it is absolute, a directory and not a link (opened with
/// `O_DIRECTORY | O_NOFOLLOW` and read with `fstat`), of the user of the shard, of mode 0700, empty, and on the file
/// system of the data directory `data`.
///
/// # Errors
///
/// `invalid_request` with the check that failed.
fn check_snapshot_dir(data: &Path, dir: &Path) -> Result<(), ShardError> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let refuse = |what: String| ShardError::invalid_request(format!("the snapshot directory {}: {what}", dir.display()));
    if !dir.is_absolute() {
        return Err(refuse("the path is not absolute".to_string()));
    }
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|error| refuse(format!("it cannot be read as a directory that is not a link: {error}")))?;
    let meta = opened.metadata().map_err(|error| refuse(format!("it cannot be read: {error}")))?;
    let euid = nix::unistd::geteuid().as_raw();
    if meta.uid() != euid {
        return Err(refuse(format!("it belongs to the user {}, not to the user of the shard ({euid})", meta.uid())));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o700 {
        return Err(refuse(format!("it has the mode {mode:04o}; it must have the mode 0700")));
    }
    let data_dev = std::fs::metadata(data).map_err(|error| refuse(format!("the data directory cannot be read: {error}")))?.dev();
    if meta.dev() != data_dev {
        return Err(refuse("it is on another file system than the data directory".to_string()));
    }
    let mut entries = std::fs::read_dir(dir).map_err(|error| refuse(format!("it cannot be listed: {error}")))?;
    if entries.next().is_some() {
        return Err(refuse("it is not empty".to_string()));
    }
    Ok(())
}
