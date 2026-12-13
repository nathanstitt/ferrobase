//! The rows of `_files`, `_file_refs` and `_file_trash` (plan 1e-2, Task 3).
//!
//! The names start with `_`, so the change capture ignores the tables and raw SQL of server code cannot read or write
//! them. Outside a transaction, a write op is its own small write transaction on the writer, with no sequence number and
//! no `Commit`; a read op runs on a reader. The statements are constants with bound values.
use rusqlite::Connection;

use crate::names::{CollectionName, RowId, UserId};
use crate::session::DbError;

/// The tables of ruling 13 of the plan, run at open.
pub(crate) const FILES_DDL: &str = "CREATE TABLE IF NOT EXISTS _files (
    id TEXT PRIMARY KEY,
    hash TEXT NOT NULL CHECK (length(hash) = 64),
    size INTEGER NOT NULL CHECK (size >= 0),
    type TEXT NOT NULL,
    name TEXT NOT NULL,
    owner TEXT,
    public INTEGER NOT NULL DEFAULT 0 CHECK (public IN (0, 1)),
    created_at INTEGER NOT NULL,
    attached_at INTEGER
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _files_hash ON _files (hash);
CREATE INDEX IF NOT EXISTS _files_unattached ON _files (attached_at, created_at);
CREATE TABLE IF NOT EXISTS _file_refs (
    file TEXT PRIMARY KEY,
    collection TEXT NOT NULL,
    record TEXT NOT NULL,
    field TEXT NOT NULL,
    UNIQUE (collection, record, field)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _file_trash (
    hash TEXT PRIMARY KEY,
    at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _file_trash_at ON _file_trash (at);";

/// A new row of `_files`: what an upload made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile {
    /// The id of the file: a ULID.
    pub id: String,
    /// The SHA-256 of the bytes: 64 lower-case hex characters.
    pub hash: String,
    /// The size in bytes.
    pub size: u64,
    /// The stored type (`type/subtype`).
    pub file_type: String,
    /// The name that the client gave.
    pub name: String,
    /// The user who uploaded the file; none for an upload of server code.
    pub owner: Option<UserId>,
}

/// The place of an attached file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePlace {
    /// The collection of the record.
    pub collection: CollectionName,
    /// The record that holds the file.
    pub record: RowId,
    /// The field of the record.
    pub field: String,
}

/// One row of `_files`, with its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    /// The id of the file.
    pub id: String,
    /// The SHA-256 of the bytes, in lower-case hex.
    pub hash: String,
    /// The size in bytes.
    pub size: u64,
    /// The stored type.
    pub file_type: String,
    /// The name that the client gave.
    pub name: String,
    /// The user who uploaded the file.
    pub owner: Option<UserId>,
    /// Whether the field that holds the file is public.
    pub public: bool,
    /// The time of the upload, in milliseconds.
    pub created_at: i64,
    /// The time of the attach, in milliseconds.
    pub attached_at: Option<i64>,
    /// The record that holds the file.
    pub place: Option<FilePlace>,
}

impl FilePlace {
    /// True when the place is the mark of a replace (its field starts with `!`): no record holds the file there.
    #[must_use]
    pub fn is_mark(&self) -> bool {
        self.field.starts_with('!')
    }
}

impl FileRecord {
    /// True when a public field of a record holds the file, so anyone may read it with no signature. A file whose place is
    /// a replace mark is held by no record: it is not public, whatever its flag says.
    #[must_use]
    pub fn is_public_and_held(&self) -> bool {
        self.public && self.place.as_ref().is_some_and(|place| !place.is_mark())
    }
}

/// One operation on the tables of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesOp {
    /// A writer op: makes the row; `created_at` is the clock of the writer.
    Create(NewFile),
    /// A reader op: the row of `id` with its place.
    Get {
        /// The id of the file.
        id: String,
    },
    /// A writer op: deletes the row of an unattached file; `not_found` for no row, `conflict` for an attached file.
    DeleteUnattached {
        /// The id of the file.
        id: String,
    },
    /// A writer op: puts `hash` in the trash, if it is not there.
    Intent {
        /// The hash of a blob.
        hash: String,
    },
    /// A reader op: the oldest hashes of the trash.
    TrashPage {
        /// The most hashes.
        limit: usize,
    },
    /// A reader op: whether a row of `_files` names `hash`.
    HashInUse {
        /// The hash of a blob.
        hash: String,
    },
    /// A writer op: deletes the trash row of `hash`.
    TrashDone {
        /// The hash of a blob.
        hash: String,
    },
    /// A writer op: deletes each unattached row with `created_at` before `before`; the hashes go to the trash.
    Trim {
        /// The limit, in milliseconds.
        before: i64,
    },
    /// A writer op: the sweep of the references.
    SweepRefs,
}

impl FilesOp {
    /// Whether the op writes (it runs on the writer).
    pub(crate) fn writes(&self) -> bool {
        !matches!(self, FilesOp::Get { .. } | FilesOp::TrashPage { .. } | FilesOp::HashInUse { .. })
    }
}

/// The answer of a [`FilesOp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesAnswer {
    /// The row that `Create` made.
    Created(FileRecord),
    /// The row of `Get`, if there is one.
    Found(Option<FileRecord>),
    /// `DeleteUnattached` deleted the row.
    Deleted,
    /// `Intent` and `TrashDone` are done.
    Done,
    /// The hashes of `TrashPage`.
    Hashes(Vec<String>),
    /// The answer of `HashInUse`.
    InUse(bool),
    /// The number of rows that `Trim` deleted.
    Trimmed(usize),
    /// The number of references that `SweepRefs` deleted.
    Swept(usize),
}

fn fail(code: &'static str, message: String) -> DbError {
    DbError { code, message, field: None, reason: None }
}

fn storage(error: &rusqlite::Error) -> DbError {
    fail("storage", format!("the table of files failed: {error}"))
}

/// A hash is the SHA-256 in 64 lower-case hex characters: no path or other text can pass.
fn check_hash(hash: &str) -> Result<(), DbError> {
    if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Ok(());
    }
    Err(fail("invalid_row", "a file hash is 64 lower-case hex characters".into()))
}

/// Deletes the row of `id` and its reference, and puts its hash in the trash. Gives whether there was a row. Each
/// delete of a `_files` row goes through here, so each hash reaches the trash.
pub(crate) fn forget(conn: &Connection, id: &str, now_ms: i64) -> rusqlite::Result<bool> {
    conn.prepare_cached("DELETE FROM _file_refs WHERE file = ?1")?.execute([id])?;
    let hash: Option<String> = conn
        .prepare_cached("DELETE FROM _files WHERE id = ?1 RETURNING hash")?
        .query_row([id], |row| row.get(0))
        .map(Some)
        .or_else(none_for_no_rows)?;
    let Some(hash) = hash else { return Ok(false) };
    conn.prepare_cached("INSERT OR IGNORE INTO _file_trash (hash, at) VALUES (?1, ?2)")?.execute(rusqlite::params![hash, now_ms])?;
    Ok(true)
}

fn create(conn: &Connection, file: &NewFile, now_ms: i64) -> Result<FileRecord, DbError> {
    check_hash(&file.hash)?;
    let size = i64::try_from(file.size).map_err(|_| fail("invalid_row", "a file size is at most i64::MAX".into()))?;
    let owner = file.owner.as_ref().map(UserId::as_str);
    conn.prepare_cached(
        "INSERT INTO _files (id, hash, size, type, name, owner, public, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
    )
    .and_then(|mut statement| statement.execute(rusqlite::params![file.id, file.hash, size, file.file_type, file.name, owner, now_ms]))
    .map_err(|error| storage(&error))?;
    get(conn, &file.id)?.ok_or_else(|| fail("storage", format!("the new file {} has no row", file.id)))
}

fn get(conn: &Connection, id: &str) -> Result<Option<FileRecord>, DbError> {
    let mut statement = conn
        .prepare_cached(
            "SELECT f.id, f.hash, f.size, f.type, f.name, f.owner, f.public, f.created_at, f.attached_at, r.collection, r.record, r.field \
             FROM _files f LEFT JOIN _file_refs r ON r.file = f.id WHERE f.id = ?1",
        )
        .map_err(|error| storage(&error))?;
    let mut rows = statement.query([id]).map_err(|error| storage(&error))?;
    let Some(row) = rows.next().map_err(|error| storage(&error))? else { return Ok(None) };
    let text = |index: usize| row.get::<_, String>(index).map_err(|error| storage(&error));
    let size: i64 = row.get(2).map_err(|error| storage(&error))?;
    let owner: Option<String> = row.get(5).map_err(|error| storage(&error))?;
    let collection: Option<String> = row.get(9).map_err(|error| storage(&error))?;
    let place = match collection {
        Some(address) => {
            let collection = CollectionName::parse(&address)
                .map_err(|error| fail("storage", format!("the file {id} has a reference to the collection \"{address}\": {error}")))?;
            Some(FilePlace { collection, record: RowId::from(text(10)?), field: text(11)? })
        }
        None => None,
    };
    Ok(Some(FileRecord {
        id: text(0)?,
        hash: text(1)?,
        size: u64::try_from(size).map_err(|_| fail("storage", format!("the file {id} has a negative size")))?,
        file_type: text(3)?,
        name: text(4)?,
        owner: owner.map(UserId::from),
        public: row.get::<_, i64>(6).map_err(|error| storage(&error))? != 0,
        created_at: row.get(7).map_err(|error| storage(&error))?,
        attached_at: row.get(8).map_err(|error| storage(&error))?,
        place,
    }))
}

fn delete_unattached(conn: &Connection, id: &str, now_ms: i64) -> Result<FilesAnswer, DbError> {
    let attached: Option<bool> = conn
        .prepare_cached(
            "SELECT attached_at IS NOT NULL OR EXISTS (SELECT 1 FROM _file_refs WHERE file = _files.id) FROM _files WHERE id = ?1",
        )
        .and_then(|mut statement| statement.query_row([id], |row| row.get(0)).map(Some).or_else(none_for_no_rows))
        .map_err(|error| storage(&error))?;
    match attached {
        None => Err(fail("not_found", format!("no file {id}"))),
        Some(true) => Err(fail("conflict", format!("the file {id} is attached to a record"))),
        Some(false) => {
            forget(conn, id, now_ms).map_err(|error| storage(&error))?;
            Ok(FilesAnswer::Deleted)
        }
    }
}

fn none_for_no_rows<T>(error: rusqlite::Error) -> rusqlite::Result<Option<T>> {
    match error {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(other),
    }
}

fn trim(conn: &Connection, before: i64, now_ms: i64) -> Result<usize, DbError> {
    let ids: Vec<String> = conn
        .prepare_cached(
            "SELECT id FROM _files WHERE attached_at IS NULL AND created_at < ?1 \
             AND NOT EXISTS (SELECT 1 FROM _file_refs WHERE file = _files.id)",
        )
        .and_then(|mut statement| statement.query_map([before], |row| row.get(0))?.collect())
        .map_err(|error| storage(&error))?;
    let mut deleted = 0;
    for id in &ids {
        if forget(conn, id, now_ms).map_err(|error| storage(&error))? {
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Runs `op` on `conn`; a write op runs in the transaction that the caller opened.
pub(crate) fn apply_on(conn: &Connection, op: &FilesOp, now_ms: i64) -> Result<FilesAnswer, DbError> {
    match op {
        FilesOp::Create(file) => create(conn, file, now_ms).map(FilesAnswer::Created),
        FilesOp::Get { id } => get(conn, id).map(FilesAnswer::Found),
        FilesOp::DeleteUnattached { id } => delete_unattached(conn, id, now_ms),
        FilesOp::Intent { hash } => {
            check_hash(hash)?;
            conn.prepare_cached("INSERT OR IGNORE INTO _file_trash (hash, at) VALUES (?1, ?2)")
                .and_then(|mut statement| statement.execute(rusqlite::params![hash, now_ms]))
                .map_err(|error| storage(&error))?;
            Ok(FilesAnswer::Done)
        }
        FilesOp::TrashPage { limit } => {
            let limit = i64::try_from(*limit).unwrap_or(i64::MAX);
            let hashes = conn
                .prepare_cached("SELECT hash FROM _file_trash ORDER BY at, hash LIMIT ?1")
                .and_then(|mut statement| statement.query_map([limit], |row| row.get(0))?.collect())
                .map_err(|error| storage(&error))?;
            Ok(FilesAnswer::Hashes(hashes))
        }
        FilesOp::HashInUse { hash } => {
            check_hash(hash)?;
            let in_use = conn
                .prepare_cached("SELECT EXISTS (SELECT 1 FROM _files WHERE hash = ?1)")
                .and_then(|mut statement| statement.query_row([hash], |row| row.get(0)))
                .map_err(|error| storage(&error))?;
            Ok(FilesAnswer::InUse(in_use))
        }
        FilesOp::TrashDone { hash } => {
            check_hash(hash)?;
            conn.prepare_cached("DELETE FROM _file_trash WHERE hash = ?1")
                .and_then(|mut statement| statement.execute([hash]))
                .map_err(|error| storage(&error))?;
            Ok(FilesAnswer::Done)
        }
        FilesOp::Trim { before } => trim(conn, *before, now_ms).map(FilesAnswer::Trimmed),
        // The sweep needs the schema: the writer runs it (`files_alone`).
        FilesOp::SweepRefs => Err(fail("storage", "the sweep of references runs on the writer, with the schema".into())),
    }
}
