//! The names that a listing gives a user, kept in `_dav_sync_names` in the background (plan dav-4, Task 4b fix rounds 1
//! and 2, I3): a `PROPFIND` with `Depth: 1` of a folder, a calendar or an address book, a `calendar-query`, an
//! `addressbook-query` and a multiget. The user then knows each listed member, so each later change of its row, also its
//! delete, moves the ctag (spec 17.3), and a later sync sends it as gone.
//!
//! The listing never waits for the write and never fails for it. The write runs in a task after the listing made its
//! answer. At most one task runs for each collection, and at most [`MOST_TASKS`] in all; a listing that finds its
//! collection or the bound busy writes nothing, with a warn log `dav_listed_names_dropped` (a later listing gives the
//! names again). Only a new or changed name is written. When the write cannot run (a busy writer, the read-only mode, a
//! fault of the storage), the task ends with a warn log `dav_listed_names_not_kept`. Each task ends with a debug log
//! `dav_listed_names_done` (with `written`, the count of names that it wrote, or the `code` of its error), which a test
//! of the server waits for; a test of the crate waits with `NameWrites::settled`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::Row;
use ferrobase_data::package_scope::PackageDb;

use crate::error::DavError;
use crate::mapping::Mapping;
use crate::object::ObjectEntry;
use crate::object::get::read_hook_hides;
use crate::resolve::blocking;
use crate::seen::HOOK_REFUSALS;
use crate::state::DavState;
use crate::sync::{Known, SyncScope, known_names, new_names, write_names};

/// The listed object rows with no stored text: the `read` hook decides if the user sees them, so their names are kept
/// only when it passes them (Task 4b fix round 5, B1). The task checks them, at most `HOOK_REFUSALS` refusals; the
/// rest is not kept, with the warn log `dav_listed_names_unchecked`.
pub struct HookCheck {
    /// The state of the package instance.
    pub(crate) state: Arc<DavState>,
    /// The user of the listing.
    pub(crate) user: VerifiedUser,
    /// The mapping of the listing.
    pub(crate) mapping: Arc<Mapping>,
    /// The object entry of the listed collection.
    pub(crate) entry: ObjectEntry,
    /// The rows to check, by id, as the user read them.
    pub(crate) rows: BTreeMap<String, Row>,
}

/// The most name tasks that run at one time.
pub const MOST_TASKS: usize = 64;

/// How a name task ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It wrote this many names (0: each name was kept before).
    Kept(usize),
    /// It wrote nothing: the code of the error.
    NotKept(String),
}

/// The name tasks of the listings of one start: one for each collection at most. The stop of the package ends them.
#[derive(Default)]
pub struct NameWrites {
    inner: Mutex<NameTasks>,
}

#[derive(Default)]
struct NameTasks {
    stopped: bool,
    tasks: BTreeMap<String, tokio::task::JoinHandle<Outcome>>,
}

/// The key of the collection `scope`: one task at most for it.
fn key_of(scope: &SyncScope) -> String {
    format!("{}\u{0}{}\u{0}{}", scope.entry, scope.collection, scope.scope)
}

impl NameWrites {
    /// Keeps the names `listed` of `scope` for the user `user` in a task, unless the names are empty, the collection has a
    /// task that runs, [`MOST_TASKS`] run, or the writes are stopped. `check` gives the rows that the `read` hook must
    /// pass first. `now` is the time of the record.
    pub fn note(&self, db: &PackageDb, user: &str, scope: &SyncScope, listed: Vec<(String, Known)>, check: Option<HookCheck>, now: i64) {
        if listed.is_empty() {
            return;
        }
        let key = key_of(scope);
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.stopped {
            return;
        }
        inner.tasks.retain(|_, task| !task.is_finished());
        if inner.tasks.contains_key(&key) || inner.tasks.len() >= MOST_TASKS {
            tracing::warn!(event = "dav_listed_names_dropped", "a name task runs: the names of this listing are not kept");
            return;
        }
        let (db, user, scope) = (db.clone(), user.to_string(), scope.clone());
        inner.tasks.insert(key, ferrobase_spawn::spawn(keep(db, user, scope, listed, check, now)));
    }

    /// The outcome of the task of `scope`, when the task waits for it (a test seam: a test waits here, so it does not
    /// race the write). `None` when no task of `scope` runs or ran.
    #[cfg(test)]
    pub async fn settled(&self, scope: &SyncScope) -> Option<Outcome> {
        let task = self.inner.lock().unwrap_or_else(PoisonError::into_inner).tasks.remove(&key_of(scope))?;
        task.await.ok()
    }

    /// Ends each task and waits for it; no task starts after it. The names of an ended task are not kept: a later
    /// listing gives them again.
    pub async fn stop(&self) {
        let tasks = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.stopped = true;
            std::mem::take(&mut inner.tasks)
        };
        for (_, task) in tasks {
            task.abort();
            // The task ends by the abort, or it had ended: its result is a cancellation or an outcome.
            let _ = task.await;
        }
    }
}

/// The work of one name task: the read of the kept names, the hook checks of the new ones, the write of those that are
/// left, and the log lines.
async fn keep(db: PackageDb, user: String, scope: SyncScope, listed: Vec<(String, Known)>, check: Option<HookCheck>, now: i64) -> Outcome {
    let outcome = write_new(db, user, scope, listed, check, now).await.unwrap_or_else(|error| Outcome::NotKept(format!("{error:?}")));
    match &outcome {
        Outcome::Kept(written) => tracing::debug!(event = "dav_listed_names_done", written, "a name task ended"),
        Outcome::NotKept(code) => {
            tracing::warn!(event = "dav_listed_names_not_kept", code, "the names of a listing cannot be kept");
            tracing::debug!(event = "dav_listed_names_done", code, "a name task ended");
        }
    }
    outcome
}

/// Reads the kept names, checks the new ones with `check`, and writes those that are left.
async fn write_new(
    db: PackageDb,
    user: String,
    scope: SyncScope,
    listed: Vec<(String, Known)>,
    check: Option<HookCheck>,
    now: i64,
) -> Result<Outcome, DavError> {
    let (read_db, read_user, read_scope) = (db.clone(), user.clone(), scope.clone());
    let new = blocking(move || {
        let ids = listed.iter().map(|(id, _)| id.clone()).collect();
        let known = known_names(&read_db, &read_user, &read_scope, ids)?;
        Ok(new_names(listed, &known))
    })
    .await?;
    let new = match check {
        Some(check) => passed(new, &check).await?,
        None => new,
    };
    blocking(move || {
        let count = new.len();
        Ok(match write_names(&db, &user, &scope, new, now) {
            Ok(()) => Outcome::Kept(count),
            Err(error) => Outcome::NotKept(error.code().to_string()),
        })
    })
    .await
}

/// The names of `names` that the user sees: a row of `check` is kept only when its `read` hook passes it, while
/// refusals are left ([`HOOK_REFUSALS`]); past that bound the rows of `check` are not kept.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of a hook call that is not a refusal or a failure.
async fn passed(names: Vec<(String, Known)>, check: &HookCheck) -> Result<Vec<(String, Known)>, DavError> {
    let mut refusals = HOOK_REFUSALS;
    let mut dropped = 0usize;
    let mut kept = Vec::with_capacity(names.len());
    for (id, name) in names {
        let Some(row) = check.rows.get(&id) else {
            kept.push((id, name));
            continue;
        };
        if refusals == 0 {
            dropped = dropped.saturating_add(1);
        } else if read_hook_hides(&check.state, &check.user, &check.mapping, &check.entry, row).await? {
            refusals -= 1;
        } else {
            kept.push((id, name));
        }
    }
    if dropped > 0 {
        tracing::warn!(
            event = "dav_listed_names_unchecked",
            dropped,
            "the read hook bound is passed: these names of a listing are not kept"
        );
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;

    use ferrobase_data::package_scope::PackageScope;
    use ferrobase_data::{Database, Options, PackageAccess, PackageName, Peers, Schema};

    use super::*;

    /// A database with the private table `_dav_sync_names`, and its directory.
    fn db() -> (Arc<Database>, PackageDb, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
        let database = Arc::new(Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open"));
        let package = PackageName::parse("dav").expect("name");
        let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
        let scope = PackageScope { package, private_tables: ["_dav_sync_names".to_string()].into(), access };
        let db = PackageDb::new(database.clone(), scope);
        // The package cannot change the schema (its migrations do, at a start of the server): the test makes the table
        // with a connection of its own, as the migration `0001_dav.sql` does.
        let file = dir.path().join("data").join("data.sqlite");
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE;
        let conn = ferrobase_data::connection::open_with_flags(file, flags).expect("connection");
        conn.execute_batch(
            "CREATE TABLE _dav_sync_names (user TEXT NOT NULL, entry TEXT NOT NULL, scope TEXT NOT NULL, id TEXT NOT NULL, \
             name TEXT NOT NULL, folder INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (user, entry, scope, id)) STRICT, WITHOUT ROWID",
        )
        .expect("table");
        (database, db, dir)
    }

    fn scope() -> SyncScope {
        SyncScope { entry: "contacts".into(), collection: "contacts/cards".into(), scope_column: "book".into(), scope: "b1".into() }
    }

    fn listed() -> Vec<(String, Known)> {
        vec![("c1".to_string(), ("c1.vcf".to_string(), false))]
    }

    /// In the read-only mode a name task writes nothing and ends with the code `read_only`; the listing does not wait for
    /// it. The twin: out of the mode the task keeps the name, and a second task of the same names writes none.
    #[test]
    fn a_name_task_in_the_read_only_mode_writes_nothing() {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
        let (database, db, _dir) = db();
        let writes = NameWrites::default();
        runtime.block_on(async {
            writes.note(&db, "u1", &scope(), listed(), None, 1);
            assert_eq!(writes.settled(&scope()).await, Some(Outcome::Kept(1)));
            writes.note(&db, "u1", &scope(), listed(), None, 2);
            assert_eq!(writes.settled(&scope()).await, Some(Outcome::Kept(0)));
            database.enter_read_only().await.expect("read-only");
            let other = vec![("c2".to_string(), ("c2.vcf".to_string(), false))];
            writes.note(&db, "u1", &scope(), other, None, 3);
            assert_eq!(writes.settled(&scope()).await, Some(Outcome::NotKept("read_only".to_string())));
        });
    }

    /// A collection with a task that runs drops the names of a second listing; another collection starts its own task.
    #[test]
    fn one_task_runs_for_each_collection() {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
        let (_database, db, _dir) = db();
        let writes = NameWrites::default();
        runtime.block_on(async {
            let (release, hold) = std::sync::mpsc::channel::<()>();
            let (started, writer_held) = std::sync::mpsc::channel::<()>();
            // The writer runs one write at a time: a write that waits on `hold` keeps the first task of `b1` running.
            let blocker = db.clone();
            let waiting = ferrobase_spawn::spawn_blocking(move || {
                blocker.write(move |_| {
                    let _ = started.send(());
                    let _ = hold.recv();
                    Ok(())
                })
            });
            ferrobase_spawn::spawn_blocking(move || writer_held.recv()).await.expect("join").expect("the writer is held");
            writes.note(&db, "u1", &scope(), listed(), None, 1);
            writes.note(&db, "u1", &scope(), vec![("c9".to_string(), ("c9.vcf".to_string(), false))], None, 1);
            let other = SyncScope { scope: "b2".into(), ..scope() };
            writes.note(&db, "u1", &other, listed(), None, 1);
            drop(release);
            waiting.await.expect("join").expect("the held write");
            assert_eq!(writes.settled(&scope()).await, Some(Outcome::Kept(1)));
            assert_eq!(writes.settled(&other).await, Some(Outcome::Kept(1)));
            let reader = db.clone();
            let ids = vec!["c1".to_string(), "c9".to_string()];
            let known = ferrobase_spawn::spawn_blocking(move || known_names(&reader, "u1", &scope(), ids)).await.expect("join");
            let known: Vec<String> = known.expect("read").into_keys().collect();
            assert_eq!(known, vec!["c1".to_string()], "the second listing of b1 was dropped");
        });
    }
}
