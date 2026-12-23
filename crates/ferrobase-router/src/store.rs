//! The control store of the router (plan 9-2, rulings 4, 5, 6 and 44): one SQLite file, `<root>/control/router.sqlite`,
//! with the orgs, the package operations and the org events.
//!
//! One writer thread owns the one connection that writes; it runs with `synchronous = FULL`, so a commit is on the disk
//! before the caller hears of it. Reads go through a second connection that is opened read-only. Each statement is
//! static text with bound values. The file has a schema version (`PRAGMA user_version`) from the first day: a version
//! that this router does not know stops the open, and the open changes nothing in such a file.
//!
//! A slug is checked ([`check_slug`]: the org name rule of the shard and the reserved list) before its row is written,
//! so each path that the router makes from a row has a checked name. A slug is never free again: an archived and a
//! purged org keep their row (ruling 5).
use std::{
    collections::BTreeMap,
    fmt,
    fs::OpenOptions,
    io,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, mpsc},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, Row, params};

use crate::root::Root;

/// The event of the operation `?1` with the kind `?2` at `?3` (ruling 23): its org, and the detail
/// `{"id":…,"op":…,"state":…}` from its row.
const OPERATION_EVENT: &str = "INSERT INTO events (org, kind, at, detail) \
     SELECT org, ?2, ?3, json_object('id', id, 'op', kind, 'state', state) FROM operations WHERE id = ?1";

/// The path of the store file below the root (ruling 3).
pub const STORE_FILE: &str = "control/router.sqlite";

/// The schema version of the store that this router writes and reads (`PRAGMA user_version`).
/// Version 2 adds `unnamed_builds`. The router is not released, so a file of version 1 is a version that it does not
/// know: no step moves an old file to the new version.
pub const STORE_VERSION: u32 = 2;

/// The reserved slugs (ruling 6). Each slug that starts with [`ARCHIVED_PREFIX`] is reserved too.
pub const RESERVED_SLUGS: &[&str] =
    &["admin", "www", "services", "imap", "smtp", "api", "mail", "mx", "archived", "autoconfig", "autodiscover", "mta-sts"];

/// The start of each reserved slug of the archive (ruling 6).
pub const ARCHIVED_PREFIX: &str = "archived-";

/// The schema of version 2. `hostnames` and `mail_domains` stay empty until part 9-3. `unnamed_builds` holds each build
/// that no org names, with the time at which the router first saw it unnamed: the sweep keeps that time over a restart.
const SCHEMA_V2: &str = "
CREATE TABLE orgs (
    id TEXT PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL CHECK (status IN ('provisioning', 'active', 'suspended', 'archived', 'purging')),
    plan TEXT NOT NULL,
    app TEXT NOT NULL,
    hidden INTEGER NOT NULL CHECK (hidden IN (0, 1)),
    build_key TEXT,
    inputs_hash TEXT,
    created_at INTEGER NOT NULL,
    purged INTEGER NOT NULL CHECK (purged IN (0, 1))
) STRICT;
CREATE TABLE operations (
    id INTEGER PRIMARY KEY,
    org TEXT NOT NULL REFERENCES orgs (id),
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    detail TEXT
) STRICT;
CREATE INDEX operations_open ON operations (ended_at);
CREATE TABLE hostnames (
    name TEXT PRIMARY KEY NOT NULL,
    org TEXT NOT NULL REFERENCES orgs (id)
) STRICT;
CREATE TABLE mail_domains (
    name TEXT PRIMARY KEY NOT NULL,
    org TEXT NOT NULL REFERENCES orgs (id)
) STRICT;
CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    org TEXT NOT NULL REFERENCES orgs (id),
    kind TEXT NOT NULL,
    at INTEGER NOT NULL,
    detail TEXT
) STRICT;
CREATE INDEX events_org ON events (org, id);
CREATE TABLE unnamed_builds (
    build_key TEXT PRIMARY KEY NOT NULL,
    since INTEGER NOT NULL
) STRICT;
PRAGMA user_version = 2;
";

/// The state of an operation that has started and has no end yet.
pub const OPERATION_STARTED: &str = "started";

/// The status of an org (ruling 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrgStatus {
    /// The create runs or stopped half way; a create with the same slug can run again (ruling 21).
    Provisioning,
    /// The org can open.
    Active,
    /// The org is closed and does not open.
    Suspended,
    /// The org is deleted: closed, its directory stays until a purge.
    Archived,
    /// The purge runs; a restart goes on with it.
    Purging,
}

impl OrgStatus {
    /// The text of the status in the store.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            OrgStatus::Provisioning => "provisioning",
            OrgStatus::Active => "active",
            OrgStatus::Suspended => "suspended",
            OrgStatus::Archived => "archived",
            OrgStatus::Purging => "purging",
        }
    }

    /// The status of the text `text`, or `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<OrgStatus> {
        match text {
            "provisioning" => Some(OrgStatus::Provisioning),
            "active" => Some(OrgStatus::Active),
            "suspended" => Some(OrgStatus::Suspended),
            "archived" => Some(OrgStatus::Archived),
            "purging" => Some(OrgStatus::Purging),
            _ => None,
        }
    }
}

impl fmt::Display for OrgStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One row of `orgs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRow {
    /// The id of the org: a ULID that the store makes at the create. It never changes.
    pub id: String,
    /// The slug: the host label and the directory name of the org. It passed [`check_slug`].
    pub slug: String,
    /// The status.
    pub status: OrgStatus,
    /// The name of the plan (a section `[plans.<name>]` of `router.toml`).
    pub plan: String,
    /// The app: a key of `RouterSettings.app_dirs` (ruling 44).
    pub app: String,
    /// True for a hidden org (a drill org): the front gives it the 404 page.
    pub hidden: bool,
    /// The key of the current build, when there is one.
    pub build_key: Option<String>,
    /// The hash of the org files of the current build, when there is one.
    pub inputs_hash: Option<String>,
    /// The time of the create, in milliseconds since the Unix epoch.
    pub created_at: i64,
    /// True when the purge deleted the org directory.
    pub purged: bool,
}

/// The fields of a new org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOrg {
    /// The slug; [`Store::create_org`] checks it with [`check_slug`].
    pub slug: String,
    /// The name of the plan.
    pub plan: String,
    /// The app: a key of `RouterSettings.app_dirs`.
    pub app: String,
    /// True for a hidden org.
    pub hidden: bool,
}

/// One change of an org row that [`Store::change_org`] writes together with its event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgChange {
    /// A new status.
    Status(OrgStatus),
    /// A new value of the flag `hidden`.
    Hidden(bool),
    /// A new plan.
    Plan(String),
}

/// One row of `operations` (ruling 20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRow {
    /// The id of the operation.
    pub id: i64,
    /// The id of the org.
    pub org: String,
    /// The kind (for example `install`).
    pub kind: String,
    /// The state: [`OPERATION_STARTED`] until the end.
    pub state: String,
    /// The start, in milliseconds since the Unix epoch.
    pub started_at: i64,
    /// The end, in milliseconds since the Unix epoch; `None` while it runs or when a restart cut it.
    pub ended_at: Option<i64>,
    /// A note of the end.
    pub detail: Option<String>,
}

/// One row of `events` (ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    /// The id of the event; a later event has a larger id.
    pub id: i64,
    /// The id of the org.
    pub org: String,
    /// The kind (for example `open`, `close`, `crash`).
    pub kind: String,
    /// The time, in milliseconds since the Unix epoch.
    pub at: i64,
    /// A note; it never holds a secret.
    pub detail: Option<String>,
}

/// An error of the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The slug fails the org name rule of the shard (`is_org_name`).
    #[error("the slug is not a valid org name (1 to 63 of a-z, 0-9 and -, not first a hyphen)")]
    InvalidSlug,
    /// The slug is reserved (ruling 6).
    #[error("the slug is reserved")]
    SlugReserved,
    /// An org with the slug exists, in any status (a slug is never free again).
    #[error("an org with this slug exists")]
    SlugTaken,
    /// No org has this slug or id.
    #[error("no org has this name")]
    UnknownOrg,
    /// No operation with this id runs.
    #[error("no running operation has this id")]
    UnknownOperation,
    /// The file has a schema version that this router does not know.
    #[error("the control store has the schema version {found}; this router knows version {STORE_VERSION} only")]
    UnknownVersion {
        /// The version of the file.
        found: u32,
    },
    /// The file has version 0 and tables: it is not a store of the router.
    #[error("the control store file holds tables of another program")]
    Foreign,
    /// The path of the store is a link or not a regular file.
    #[error("the control store {0} is not a regular file")]
    NotAFile(PathBuf),
    /// A directory above the store file is a symbolic link.
    #[error(
        "the control store {path} is below the symbolic link {link}; the router refuses a symbolic link in the path of its store: give the path with no link"
    )]
    LinkAbove {
        /// The store file.
        path: PathBuf,
        /// The first directory above the file that is a link.
        link: PathBuf,
    },
    /// A row holds a value that the store does not write.
    #[error("a row of the control store holds the unknown value {0}")]
    BadRow(String),
    /// The file cannot be made or read.
    #[error("the control store file: {0}")]
    Io(#[from] io::Error),
    /// SQLite failed.
    #[error("the control store: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The writer thread or a read task ended.
    #[error("the control store is closed")]
    Closed,
    /// The system gives no random bytes for an org id.
    #[error("the system gives no random bytes")]
    Random,
}

impl StoreError {
    /// The fixed code of the error, for the admin answer.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            StoreError::InvalidSlug => "invalid_slug",
            StoreError::SlugReserved => "slug_reserved",
            StoreError::SlugTaken => "slug_taken",
            StoreError::UnknownOrg => "unknown_org",
            StoreError::UnknownOperation => "unknown_operation",
            StoreError::UnknownVersion { .. } => "unknown_version",
            StoreError::Foreign => "foreign_store",
            // A link above the file is the same refusal as a link at the file: no new code.
            StoreError::NotAFile(_) | StoreError::LinkAbove { .. } => "not_a_file",
            StoreError::BadRow(_) => "bad_row",
            StoreError::Io(_) | StoreError::Sqlite(_) | StoreError::Closed | StoreError::Random => "store_failed",
        }
    }
}

/// Checks `slug` for a new org: the org name rule of the shard (ruling 24), then the reserved list (ruling 6).
///
/// # Errors
///
/// [`StoreError::InvalidSlug`] or [`StoreError::SlugReserved`].
pub fn check_slug(slug: &str) -> Result<(), StoreError> {
    if !ferrobase_shard_protocol::is_org_name(slug) {
        return Err(StoreError::InvalidSlug);
    }
    if RESERVED_SLUGS.contains(&slug) || slug.starts_with(ARCHIVED_PREFIX) {
        return Err(StoreError::SlugReserved);
    }
    Ok(())
}

/// One write: it runs on the writer thread with the writer connection.
type WriteJob = Box<dyn FnOnce(&mut Connection) + Send>;

/// B12: the drop of this value at the end of the writer thread writes one `error` line when a panic ends the thread.
/// The normal end (each sender is gone) writes nothing.
struct WriterEnd;

impl Drop for WriterEnd {
    fn drop(&mut self) {
        if std::thread::panicking() {
            tracing::error!("the writer thread of the store ended by a panic; each later write of the store fails");
        }
    }
}

/// The control store. A clone shares the one writer and the one reader.
#[derive(Clone)]
pub struct Store {
    /// The queue of the writer thread; the thread ends when each clone is dropped.
    writer: mpsc::Sender<WriteJob>,
    /// The read-only connection.
    reader: Arc<Mutex<Connection>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// Opens or makes the store of `root` (`<root>/control/router.sqlite`).
    ///
    /// # Errors
    ///
    /// See [`Store::open_file`].
    pub fn open(root: &Root) -> Result<Store, StoreError> {
        Store::open_file(&root.path().join(STORE_FILE))
    }

    /// Opens or makes the store file `path`. A new file is 0600; a link at `path` or above it is refused. When the
    /// writer thread ends by a panic, it writes one `error` line ([`WriterEnd`]); each later write gives
    /// [`StoreError::Closed`].
    ///
    /// # Errors
    ///
    /// The path is a link, is below a link or is not a regular file, the file is not a database, it has a schema
    /// version that this router does not know or tables of another program, or the writer thread does not start.
    pub fn open_file(path: &Path) -> Result<Store, StoreError> {
        // SQLite (`SQLITE_OPEN_NOFOLLOW`) refuses a link in any part of the path with only `CANTOPEN`; this names the
        // link, and `make_file` makes no file through it.
        if let Some(link) = crate::root::link_above(path)? {
            return Err(StoreError::LinkAbove { path: path.to_owned(), link });
        }
        make_file(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut writer = ferrobase_data::connection::open_with_flags(path, flags)?;
        writer.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        migrate(&mut writer)?;
        writer.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;")?;
        let read_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let reader = ferrobase_data::connection::open_with_flags(path, read_flags)?;
        reader.execute_batch("PRAGMA busy_timeout = 5000;")?;
        let (sender, receiver) = mpsc::channel::<WriteJob>();
        ferrobase_spawn::thread("router-store").spawn(move || {
            let _end = WriterEnd;
            while let Ok(job) = receiver.recv() {
                job(&mut writer);
            }
        })?;
        Ok(Store { writer: sender, reader: Arc::new(Mutex::new(reader)) })
    }

    /// Runs `work` on the writer thread and gives its result.
    async fn write<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (answer, result) = tokio::sync::oneshot::channel();
        let job: WriteJob = Box::new(move |conn| {
            // A caller that went away no longer waits for the result; the write is done all the same.
            let _ = answer.send(work(conn));
        });
        self.writer.send(job).map_err(|_| StoreError::Closed)?;
        result.await.map_err(|_| StoreError::Closed)?
    }

    /// Runs `work` with the read-only connection on a blocking thread and gives its result.
    async fn read<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let reader = Arc::clone(&self.reader);
        ferrobase_spawn::spawn_blocking(move || {
            // A panic of an earlier read leaves no half state in a read-only connection.
            let conn = reader.lock().unwrap_or_else(PoisonError::into_inner);
            work(&conn)
        })
        .await
        .map_err(|_| StoreError::Closed)?
    }

    /// Makes the org `new` with the status `provisioning` at `at` (milliseconds since the Unix epoch).
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidSlug`], [`StoreError::SlugReserved`], [`StoreError::SlugTaken`] (also for an archived or a
    /// purged org), or a failure of the store.
    pub async fn create_org(&self, new: NewOrg, at: i64) -> Result<OrgRow, StoreError> {
        check_slug(&new.slug)?;
        let mut random = [0_u8; 10];
        getrandom::fill(&mut random).map_err(|_| StoreError::Random)?;
        let row = OrgRow {
            id: ferrobase_data::names::new_ulid(u64::try_from(at).unwrap_or(0), random),
            slug: new.slug,
            status: OrgStatus::Provisioning,
            plan: new.plan,
            app: new.app,
            hidden: new.hidden,
            build_key: None,
            inputs_hash: None,
            created_at: at,
            purged: false,
        };
        let written = row.clone();
        self.write(move |conn| {
            let inserted = conn
                .prepare_cached(
                    "INSERT INTO orgs (id, slug, status, plan, app, hidden, build_key, inputs_hash, created_at, purged)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, ?7, 0)",
                )?
                .execute(params![
                    written.id,
                    written.slug,
                    written.status.as_str(),
                    written.plan,
                    written.app,
                    written.hidden,
                    written.created_at
                ]);
            match inserted {
                Ok(_) => Ok(()),
                Err(error) if is_unique_violation(&error) => Err(StoreError::SlugTaken),
                Err(error) => Err(StoreError::Sqlite(error)),
            }
        })
        .await?;
        Ok(row)
    }

    /// The org with the slug `slug`, or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn org_by_slug(&self, slug: &str) -> Result<Option<OrgRow>, StoreError> {
        let slug = slug.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, slug, status, plan, app, hidden, build_key, inputs_hash, created_at, purged FROM orgs WHERE slug = ?1",
            )?;
            let row = statement.query_row(params![slug], |row| Ok(org_from_row(row))).optional()?;
            row.transpose()
        })
        .await
    }

    /// Each org, in the order of the slugs.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn orgs(&self) -> Result<Vec<OrgRow>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, slug, status, plan, app, hidden, build_key, inputs_hash, created_at, purged FROM orgs ORDER BY slug",
            )?;
            let rows = statement.query_map([], |row| Ok(org_from_row(row)))?;
            let mut orgs = Vec::new();
            for row in rows {
                orgs.push(row??);
            }
            Ok(orgs)
        })
        .await
    }

    /// Sets the status of the org `slug`. The store checks no move: the admin ops do (ruling 5).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_status(&self, slug: &str, status: OrgStatus) -> Result<(), StoreError> {
        let slug = slug.to_owned();
        self.write(move |conn| {
            one_org(conn.prepare_cached("UPDATE orgs SET status = ?2 WHERE slug = ?1")?.execute(params![slug, status.as_str()])?)
        })
        .await
    }

    /// Marks the org `slug` as purged at `at`: the status `archived` and `purged = 1`, with the event `purged`, in one
    /// transaction (ruling 5; B6, as [`Store::change_org`]).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_purged(&self, slug: &str, at: i64) -> Result<(), StoreError> {
        let slug = slug.to_owned();
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the change.
            let tx = conn.transaction()?;
            let id: String = tx
                .query_row("SELECT id FROM orgs WHERE slug = ?1", params![slug], |row| row.get(0))
                .optional()?
                .ok_or(StoreError::UnknownOrg)?;
            tx.execute("UPDATE orgs SET status = 'archived', purged = 1 WHERE id = ?1", params![id])?;
            tx.execute("INSERT INTO events (org, kind, at, detail) VALUES (?1, 'purged', ?2, NULL)", params![id, at])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Sets the flag `hidden` of the org `slug`.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_hidden(&self, slug: &str, hidden: bool) -> Result<(), StoreError> {
        let slug = slug.to_owned();
        self.write(move |conn| one_org(conn.prepare_cached("UPDATE orgs SET hidden = ?2 WHERE slug = ?1")?.execute(params![slug, hidden])?))
            .await
    }

    /// Sets the plan of the org `slug`.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_plan(&self, slug: &str, plan: &str) -> Result<(), StoreError> {
        let (slug, plan) = (slug.to_owned(), plan.to_owned());
        self.write(move |conn| one_org(conn.prepare_cached("UPDATE orgs SET plan = ?2 WHERE slug = ?1")?.execute(params![slug, plan])?))
            .await
    }

    /// Sets the current build of the org `slug`: its key and the hash of the org files that it was built from.
    ///
    /// Each caller holds the sweep lock of [`crate::builds::Builds`] (checklist 5): a sweep then never sees a key that is
    /// sealed but not yet named, nor deletes a key between its check and this write.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_build(&self, slug: &str, build_key: &str, inputs_hash: &str) -> Result<(), StoreError> {
        let (slug, build_key, inputs_hash) = (slug.to_owned(), build_key.to_owned(), inputs_hash.to_owned());
        self.write(move |conn| {
            let changed = conn.prepare_cached("UPDATE orgs SET build_key = ?2, inputs_hash = ?3 WHERE slug = ?1")?.execute(params![
                slug,
                build_key,
                inputs_hash
            ])?;
            one_org(changed)
        })
        .await
    }

    /// Records that no org names the build `build_key` since `at`; an earlier record of the key stays.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn mark_unnamed(&self, build_key: &str, at: i64) -> Result<(), StoreError> {
        let build_key = build_key.to_owned();
        self.write(move |conn| {
            conn.prepare_cached("INSERT OR IGNORE INTO unnamed_builds (build_key, since) VALUES (?1, ?2)")?
                .execute(params![build_key, at])?;
            Ok(())
        })
        .await
    }

    /// Removes the record of the build `build_key` (an org names it again, or it was deleted).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn clear_unnamed(&self, build_key: &str) -> Result<(), StoreError> {
        let build_key = build_key.to_owned();
        self.write(move |conn| {
            conn.prepare_cached("DELETE FROM unnamed_builds WHERE build_key = ?1")?.execute(params![build_key])?;
            Ok(())
        })
        .await
    }

    /// Each recorded unnamed build, with the time since which no org names it.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn unnamed_builds(&self) -> Result<BTreeMap<String, i64>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached("SELECT build_key, since FROM unnamed_builds")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<BTreeMap<_, _>, _>>()?)
        })
        .await
    }

    /// Writes `change` of the org `slug` and its event (`kind` at `at`, with `detail`) in one transaction: both, or
    /// neither. `detail` never holds a secret (checklist 51). The store checks no move of a status: the admin ops do.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store (then nothing is written).
    pub async fn change_org(&self, slug: &str, change: OrgChange, kind: &str, at: i64, detail: Option<&str>) -> Result<(), StoreError> {
        let (slug, kind, detail) = (slug.to_owned(), kind.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the change.
            let tx = conn.transaction()?;
            let id: String = tx
                .query_row("SELECT id FROM orgs WHERE slug = ?1", params![slug], |row| row.get(0))
                .optional()?
                .ok_or(StoreError::UnknownOrg)?;
            match &change {
                OrgChange::Status(status) => tx.execute("UPDATE orgs SET status = ?2 WHERE id = ?1", params![id, status.as_str()])?,
                OrgChange::Hidden(hidden) => tx.execute("UPDATE orgs SET hidden = ?2 WHERE id = ?1", params![id, hidden])?,
                OrgChange::Plan(plan) => tx.execute("UPDATE orgs SET plan = ?2 WHERE id = ?1", params![id, plan])?,
            };
            tx.execute("INSERT INTO events (org, kind, at, detail) VALUES (?1, ?2, ?3, ?4)", params![id, kind, at, detail])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Writes the row of a new operation of the org `org` (an org id) with the state [`OPERATION_STARTED`], before
    /// its first change (ruling 20), with its event `operation_started` (ruling 23), and gives its id.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn start_operation(&self, org: &str, kind: &str, at: i64) -> Result<i64, StoreError> {
        self.insert_operation(org, kind, at, None).await
    }

    /// The row of a new operation and its event `operation_started` (ruling 23) in one transaction: both, or neither.
    async fn insert_operation(&self, org: &str, kind: &str, at: i64, detail: Option<&str>) -> Result<i64, StoreError> {
        let (org, kind, detail) = (org.to_owned(), kind.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the row.
            let tx = conn.transaction()?;
            let inserted = tx
                .prepare_cached("INSERT INTO operations (org, kind, state, started_at, detail) VALUES (?1, ?2, ?3, ?4, ?5)")?
                .execute(params![org, kind, OPERATION_STARTED, at, detail]);
            let id = match inserted {
                Ok(_) => tx.last_insert_rowid(),
                Err(error) if is_foreign_key_violation(&error) => return Err(StoreError::UnknownOrg),
                Err(error) => return Err(StoreError::Sqlite(error)),
            };
            tx.prepare_cached(OPERATION_EVENT)?.execute(params![id, "operation_started", at])?;
            tx.commit()?;
            Ok(id)
        })
        .await
    }

    /// [`Store::start_operation`] with the note `detail` of its start (the old build of a package operation, which the
    /// restore of ruling 20 needs). `detail` never holds a secret.
    ///
    /// # Errors
    ///
    /// As [`Store::start_operation`].
    pub async fn start_operation_with(&self, org: &str, kind: &str, at: i64, detail: &str) -> Result<i64, StoreError> {
        self.insert_operation(org, kind, at, Some(detail)).await
    }

    /// Ends the running operation `id` with the state `state` at `at`, and writes its event `operation_ended` (ruling
    /// 23) in the same transaction.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOperation`] when no running operation has the id, or a failure of the store.
    pub async fn end_operation(&self, id: i64, state: &str, at: i64, detail: Option<&str>) -> Result<(), StoreError> {
        let (state, detail) = (state.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let changed = tx
                .prepare_cached("UPDATE operations SET state = ?2, ended_at = ?3, detail = ?4 WHERE id = ?1 AND ended_at IS NULL")?
                .execute(params![id, state, at, detail])?;
            if changed != 1 {
                return Err(StoreError::UnknownOperation);
            }
            tx.prepare_cached(OPERATION_EVENT)?.execute(params![id, "operation_ended", at])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Sets the state of the running operation `id` to `state`; it stays with no end (M1, I1).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOperation`] when no running operation has the id, or a failure of the store.
    pub async fn set_operation_state(&self, id: i64, state: &str) -> Result<(), StoreError> {
        let state = state.to_owned();
        self.write(move |conn| {
            let changed =
                conn.prepare_cached("UPDATE operations SET state = ?2 WHERE id = ?1 AND ended_at IS NULL")?.execute(params![id, state])?;
            if changed == 1 { Ok(()) } else { Err(StoreError::UnknownOperation) }
        })
        .await
    }

    /// True when the org `org` (an org id) has an operation with no end: the org does not open until it ends (I1).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn has_open_operation(&self, org: &str) -> Result<bool, StoreError> {
        let org = org.to_owned();
        self.read(move |conn| {
            let found =
                conn.prepare_cached("SELECT 1 FROM operations WHERE org = ?1 AND ended_at IS NULL LIMIT 1")?.exists(params![org])?;
            Ok(found)
        })
        .await
    }

    /// Each operation of the org `org` (an org id), in the order of their start.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn operations(&self, org: &str) -> Result<Vec<OperationRow>, StoreError> {
        let org = org.to_owned();
        self.read(move |conn| {
            let mut statement = conn
                .prepare_cached("SELECT id, org, kind, state, started_at, ended_at, detail FROM operations WHERE org = ?1 ORDER BY id")?;
            let rows = statement.query_map(params![org], |row| {
                Ok(OperationRow {
                    id: row.get(0)?,
                    org: row.get(1)?,
                    kind: row.get(2)?,
                    state: row.get(3)?,
                    started_at: row.get(4)?,
                    ended_at: row.get(5)?,
                    detail: row.get(6)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// Each operation with no end, in the order of their start: the router restores each at its start (ruling 20).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn open_operations(&self) -> Result<Vec<OperationRow>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, org, kind, state, started_at, ended_at, detail FROM operations WHERE ended_at IS NULL ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(OperationRow {
                    id: row.get(0)?,
                    org: row.get(1)?,
                    kind: row.get(2)?,
                    state: row.get(3)?,
                    started_at: row.get(4)?,
                    ended_at: row.get(5)?,
                    detail: row.get(6)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// Writes an event of the org `org` (an org id) and gives its id. `detail` never holds a secret (checklist 51).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn add_event(&self, org: &str, kind: &str, at: i64, detail: Option<&str>) -> Result<i64, StoreError> {
        let (org, kind, detail) = (org.to_owned(), kind.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            let inserted = conn
                .prepare_cached("INSERT INTO events (org, kind, at, detail) VALUES (?1, ?2, ?3, ?4)")?
                .execute(params![org, kind, at, detail]);
            match inserted {
                Ok(_) => Ok(conn.last_insert_rowid()),
                Err(error) if is_foreign_key_violation(&error) => Err(StoreError::UnknownOrg),
                Err(error) => Err(StoreError::Sqlite(error)),
            }
        })
        .await
    }

    /// The events of the org `org` (an org id), in the order of their writes.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn events(&self, org: &str) -> Result<Vec<EventRow>, StoreError> {
        let org = org.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare_cached("SELECT id, org, kind, at, detail FROM events WHERE org = ?1 ORDER BY id")?;
            let rows = statement.query_map(params![org], |row| {
                Ok(EventRow { id: row.get(0)?, org: row.get(1)?, kind: row.get(2)?, at: row.get(3)?, detail: row.get(4)? })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// The `synchronous` setting of the writer connection (2 is `FULL`), for the test of ruling 4.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    #[cfg(feature = "test-support")]
    pub async fn writer_synchronous(&self) -> Result<i64, StoreError> {
        self.write(|conn| Ok(conn.query_row("PRAGMA synchronous", [], |row| row.get(0))?)).await
    }
}

/// Makes the store file with mode 0600 when it is absent, and refuses a link or another kind of file at `path`.
fn make_file(path: &Path) -> Result<(), StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err(StoreError::NotAFile(path.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // `create_new` does not follow a link that appears at the path in between: the create then fails.
            OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
            Ok(())
        }
        Err(error) => Err(StoreError::Io(error)),
    }
}

/// Checks the schema version of the writer connection, and writes the schema into a new file, in one transaction.
fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        0 => {
            let tables: i64 = tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
            if tables != 0 {
                return Err(StoreError::Foreign);
            }
            tx.execute_batch(SCHEMA_V2)?;
        }
        STORE_VERSION => {}
        found => return Err(StoreError::UnknownVersion { found }),
    }
    tx.commit()?;
    Ok(())
}

/// An org row of a `SELECT` of the columns of `orgs` in the order of the schema.
fn org_from_row(row: &Row<'_>) -> Result<OrgRow, StoreError> {
    let status: String = row.get(2)?;
    Ok(OrgRow {
        id: row.get(0)?,
        slug: row.get(1)?,
        status: OrgStatus::parse(&status).ok_or(StoreError::BadRow(status))?,
        plan: row.get(3)?,
        app: row.get(4)?,
        hidden: row.get(5)?,
        build_key: row.get(6)?,
        inputs_hash: row.get(7)?,
        created_at: row.get(8)?,
        purged: row.get(9)?,
    })
}

/// `Ok` when an update changed one org, else [`StoreError::UnknownOrg`].
fn one_org(changed: usize) -> Result<(), StoreError> {
    if changed == 1 { Ok(()) } else { Err(StoreError::UnknownOrg) }
}

/// True for the error of a `UNIQUE` index (the slug), not of the primary key.
fn is_unique_violation(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

/// True for the error of a `REFERENCES` constraint.
fn is_foreign_key_violation(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY)
}
