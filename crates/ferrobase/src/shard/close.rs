//! The close of an org of a shard (plan 9-1, Task 6, ruling 13), and the read-only mode (ruling 14) and the snapshot
//! (ruling 15) of an open org.
//!
//! The close runs in this order: (1) the org is marked closing, so each new HTTP request gets 503 with `Retry-After: 1`,
//! each new connection of the listener socket is closed with no byte (Task 8), and a snapshot copy that runs stops; (2)
//! the read-only mode turns on (hooks past their limit are dropped, and the mode turns on all the same); (3) the close
//! waits up to its drain for the HTTP requests in flight (not the sync sockets and the streams); (4) the instance closes
//! in order, which first closes each sync socket with 1012 ("service restart"), so that its client connects again at
//! once, (5) then stops the services of its Rust packages, whose listeners stop with their grace (`Listener::stop`: the
//! accepts end, each open connection sees `stopping`, and the rest is cut after the grace), (6) then the rest of the stop
//! of `serve`; (7) the slot of the org goes. The other orgs are not touched. The close runs
//! on a task of its own: a caller that goes away does not stop it, and a second caller awaits the same close. A close
//! whose stop fails (`StopError`) or that panics quarantines the org and its data directory, and marks the shard failed:
//! the shard then closes the other orgs and exits 70 (ruling 10).
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ferrobase_sync::server::CLOSE_SERVICE_RESTART;
use futures_util::FutureExt as _;

use super::{
    Inner, OrgName, OrgSlot, Shard, ShardCode, ShardError,
    protocol::{MAX_DRAIN_MS, SnapshotAnswer},
    slot::{CloseResult, CloseTask, OrgApp},
};

/// The longest time of the hooks of an enter of the read-only mode (the flush of the document rooms, ruling 14). Past it,
/// an enter of `/org/read-only` fails and the mode stays as it was; the enter of a close turns the mode on all the same.
pub const READ_ONLY_HOOKS_LIMIT: Duration = Duration::from_secs(30);

/// The databases of `<data>/db` that a snapshot copies, in this order: the main database (whose copy checks its
/// `database_id`) and the log database. A copy lists only these files; another file of the directory is not a database
/// of the org (the Task 6 ruling M6).
const DATABASES: [&str; 2] = ["data.sqlite", ferrobase_log::database::LOG_FILE];

impl Shard {
    /// The app of the open or closing org `org`.
    #[must_use]
    pub fn app(&self, org: &OrgName) -> Option<Arc<OrgApp>> {
        self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).slots.get(org).map(|slot| Arc::clone(slot.app()))
    }

    /// Closes the org `org` in the order of ruling 13, with `drain` (at most 60 s) as the longest wait for its HTTP
    /// requests in flight. A close of an org whose boot runs awaits the boot, then closes the org (the Task 6 ruling M1).
    /// A second close of a closing org awaits the same close. The close runs to its end when the caller goes away.
    ///
    /// # Errors
    ///
    /// `not_open` for an org that is not open and has no boot that runs, or whose boot failed; `stop_failed` for a stop
    /// that did not end in order: the org and its data directory are quarantined, and [`Shard::failed`] resolves, so that
    /// the shard closes its other orgs and exits 70 (ruling 10).
    pub async fn close(&self, org: &OrgName, drain: Duration) -> Result<(), ShardError> {
        let drain = drain.min(Duration::from_millis(MAX_DRAIN_MS));
        let boot = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).opening.get(org).map(|opening| opening.boot.clone());
        if let Some(boot) = boot {
            tracing::info!(event = "close_waits_for_boot", %org, "the close of the org waits for its boot");
            // A boot that fails leaves no slot: the close below is then `not_open`.
            let _ = boot.await;
        }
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
    /// at a time; the hooks of an enter have [`READ_ONLY_HOOKS_LIMIT`] on the timer of the shard, from the moment the
    /// enter holds the lock of the mode. Gives the sequence number of the last commit when the mode is on.
    ///
    /// # Errors
    ///
    /// `not_open` for an org that is not open or that closes; `read_only_failed` for a writer that stopped or hooks that
    /// did not end in their limit (the mode is then as it was before).
    pub async fn set_read_only(&self, org: &OrgName, on: bool) -> Result<Option<u64>, ShardError> {
        let app = self.open_app(org)?;
        app.set_read_only(on, &*self.inner.timer, READ_ONLY_HOOKS_LIMIT).await
    }

    /// Writes an online copy of each database of the open org `org` into `dir` with `ferrobase_backup::copy` (ruling 15):
    /// `data.sqlite` and `logs.sqlite` of `<data>/db`, by name. No secret file of the data directory (`secret.key`,
    /// `secret.key.new`) and no file blob is copied. The mode stays on until the copy ends; the close of the org cancels a
    /// copy that runs (the Task 6 ruling M4).
    ///
    /// The checks of `dir` run once, before the copy; the copy then writes by path into `dir`. A change of `dir` between
    /// the two needs the user of the shard, who owns the 0700 directory: the supervisor, which is trusted (the Task 6
    /// ruling M5).
    ///
    /// # Errors
    ///
    /// `not_open`; `not_read_only` when the mode is off; `invalid_request` for a `dir` that is not absolute, not a
    /// directory, a link, not of the user of the shard, not of mode 0700, not empty, on another file system than the data
    /// directory, or nested in or holding the data directory of an open or opening org (the Task 6 ruling I3); `closing`
    /// when the close of the org cancelled the copy; `snapshot_failed` for a copy that failed (the files that were copied
    /// stay in `dir`).
    pub async fn snapshot(&self, org: &OrgName, dir: &Path) -> Result<SnapshotAnswer, ShardError> {
        let app = self.open_app(org)?;
        if dir.is_absolute()
            && let Ok(resolved) = std::fs::canonicalize(dir)
            && let Some(holder) = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).data_holder(&resolved)
        {
            return Err(ShardError::invalid_request(format!(
                "the snapshot directory {} is in, or holds, the data directory of the org {holder}",
                dir.display()
            )));
        }
        let data = app.data().to_path_buf();
        let dir = dir.to_path_buf();
        let (cancel, cancelled) = app.copy_cancel();
        #[cfg(feature = "test-support")]
        let held = self.inner.seams.hold_snapshots.then(|| (Arc::clone(&self.inner), cancelled.clone()));
        #[cfg(not(feature = "test-support"))]
        drop(cancelled);
        app.with_read_only(|seq| async move {
            #[cfg(feature = "test-support")]
            if let Some((inner, mut cancelled)) = held {
                inner.snapshots_held.send_modify(|held| *held += 1);
                // The sender lives as long as the app.
                let _ = cancelled.wait_for(|cancelled| *cancelled).await;
            }
            let files = ferrobase_log::spawn_blocking(move || copy_databases(&data, &dir, &cancel))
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
    /// The close of `app` that runs, or a new one with `drain`. The org is marked closing at once. The close runs on a
    /// task of its own, and a second task awaits it and handles its panic (quarantine, failure, removal of the slot), so
    /// that this runs also when no caller awaits the close (the Task 6 review I2).
    pub(super) fn start_close(inner: &Arc<Inner>, app: &Arc<OrgApp>, drain: Duration) -> CloseTask {
        app.mark_closing();
        app.close_task(|| {
            let org = app.name().clone();
            let data = app.data().to_path_buf();
            let failed_inner = Arc::clone(inner);
            // Workers of the shard: detached, as the boot is. The instance closes in its own `org` span.
            let task = ferrobase_log::spawn_detached(Inner::close_org(Arc::clone(inner), Arc::clone(app), drain));
            let watched = ferrobase_log::spawn_detached(async move {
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
            });
            async move { watched.await.unwrap_or_else(|error| Err(format!("the watch of the close ended: {error}"))) }.boxed().shared()
        })
    }

    /// The steps of the close of `app` (ruling 13), then the removal of its slot.
    async fn close_org(inner: Arc<Inner>, app: Arc<OrgApp>, drain: Duration) -> CloseResult {
        let org = app.name().clone();
        tracing::info!(event = "org_closing", %org, drain_ms = drain.as_millis(), "the close of the org starts");
        if let Err(error) = app.enter_for_close(&*inner.timer, READ_ONLY_HOOKS_LIMIT).await {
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
        #[cfg(feature = "test-support")]
        if inner.seams.panic_close.as_deref() == Some(org.as_str()) {
            panic!("the close of the org {org} panics (--test-panic-close)");
        }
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

    /// Quarantines the org `org` and its data directory `data` for the life of the process, and removes its slot.
    fn quarantine(&self, org: &OrgName, data: PathBuf) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.slots.remove(org);
        table.quarantined_orgs.insert(org.clone());
        table.quarantined_data.insert(data);
    }
}

/// Copies each database of [`DATABASES`] of the data directory `data` into `dir` (ruling 15), after the checks of
/// `dir`; gives the names of the files. `cancel` stops the copy at its next step (the close of the org).
///
/// # Errors
///
/// `invalid_request` for a `dir` that a check refuses; `closing` when `cancel` stopped the copy; `snapshot_failed` for a
/// copy that failed.
fn copy_databases(data: &Path, dir: &Path, cancel: &AtomicBool) -> Result<Vec<String>, ShardError> {
    check_snapshot_dir(data, dir)?;
    let db = data.join("db");
    let failed = |what: String| ShardError::new(ShardCode::SnapshotFailed, what);
    let closing = || ShardError::new(ShardCode::Closing, "the org closes: the copy of the snapshot stopped");
    let mut names = Vec::new();
    for name in DATABASES {
        if cancel.load(Ordering::SeqCst) {
            return Err(closing());
        }
        let file = db.join(name);
        // The log database is made at the first start; the main database is always there.
        if name != DATABASES[0] && std::fs::symlink_metadata(&file).is_err() {
            continue;
        }
        let source = ferrobase_backup::copy::open_source(&file)
            .map_err(|error| failed(format!("the database {name} cannot be opened for the copy: {error}")))?;
        let (dest, pacer) = (dir.join(name), &ferrobase_backup::copy::SystemPacer);
        // The main database has the `database_id` of `_meta`, which the copy checks; the log database has no `_meta`.
        let copied = if name == DATABASES[0] {
            ferrobase_backup::copy::copy_database(&source, &dest, cancel, pacer, None)
        } else {
            ferrobase_backup::copy::copy_database_without_id(&source, &dest, cancel, pacer)
        };
        match copied {
            Ok(_) => names.push(name.to_string()),
            Err(ferrobase_backup::BackupError::Cancelled) => return Err(closing()),
            Err(error) => return Err(failed(format!("the copy of the database {name} failed: {error}"))),
        }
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
