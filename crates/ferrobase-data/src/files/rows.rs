//! The rows of `_files`, `_file_refs`, `_file_trash` (plan 1e-2, Task 3), `_file_thumbs` and `_file_store` (plan 1e-5).
//!
//! The names start with `_`, so the change capture ignores the tables and raw SQL of server code cannot read or write
//! them. Outside a transaction, a write op is its own small write transaction on the writer, with no sequence number and
//! no `Commit`; a read op runs on a reader. The statements are constants with bound values.
use rusqlite::Connection;

use super::store::StoreIdentity;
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
CREATE INDEX IF NOT EXISTS _file_trash_at ON _file_trash (at);
CREATE TABLE IF NOT EXISTS _file_thumbs (
    hash TEXT NOT NULL CHECK (length(hash) = 64),
    size TEXT NOT NULL,
    thumb_hash TEXT CHECK (thumb_hash IS NULL OR length(thumb_hash) = 64),
    bytes INTEGER CHECK ((thumb_hash IS NULL) = (bytes IS NULL) AND (bytes IS NULL OR bytes >= 0)),
    at INTEGER NOT NULL,
    PRIMARY KEY (hash, size)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _file_thumbs_thumb ON _file_thumbs (thumb_hash) WHERE thumb_hash IS NOT NULL;
CREATE TABLE IF NOT EXISTS _file_store (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    identity TEXT NOT NULL,
    at INTEGER NOT NULL
) STRICT;";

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
    /// A writer op: reads the row of `source` and inserts a new unattached row `id` with its hash, size, type, name and
    /// owner (or `owner`, when it is given); `not_found` when the source row is gone.
    Duplicate {
        /// The id of the row to copy.
        source: String,
        /// The id of the new row.
        id: String,
        /// The owner of the new row; `None` keeps the owner of the source.
        owner: Option<String>,
    },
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
    /// A reader op: the thumbnail of `hash` at `size`: `None` no row; `Some(None)` a failed decode; `Some(Some((h, n)))`
    /// the blob `h` of `n` bytes.
    ThumbGet {
        /// The hash of the source blob.
        hash: String,
        /// The size text (`<w>x<h>`).
        size: String,
    },
    /// A writer op: records a thumbnail (`Some((thumb_hash, bytes))`) or a failed decode (`None`), only while a `_files`
    /// row names `hash` and no row of (`hash`, `size`) exists.
    ThumbDone {
        /// The hash of the source blob.
        hash: String,
        /// The size text (`<w>x<h>`).
        size: String,
        /// The thumbnail blob and its length, or `None` for a failed decode.
        thumb: Option<(String, u64)>,
    },
    /// A reader op: the identity text of `_file_store`, if a row exists.
    StoreGet,
    /// A writer op: sets the identity text (checked by `StoreIdentity::parse`).
    StoreSet {
        /// The identity text.
        identity: String,
    },
    /// A reader op: the distinct hashes of `_files.hash` and `_file_thumbs.thumb_hash` above `after`, in order, at most
    /// `limit`.
    BlobPage {
        /// The last hash of the page before.
        after: Option<String>,
        /// The most hashes.
        limit: usize,
    },
    /// A reader op: whether any `_files` row, thumbnail blob or trash row exists.
    HasBlobs,
    /// A writer op: deletes each thumbnail row whose blob is `thumb_hash`, unless a `_files` row names that hash as a file
    /// blob. Gives `Swept(n)`, the rows deleted. `migrate-store` uses it for a thumbnail blob that the old store lost: the
    /// thumbnail is made again at the next request. The blob is not put in the trash (it is not in the store).
    ThumbDrop {
        /// The hash of the thumbnail blob.
        thumb_hash: String,
    },
}

impl FilesOp {
    /// Whether the op writes (it runs on the writer).
    pub(crate) fn writes(&self) -> bool {
        !matches!(
            self,
            FilesOp::Get { .. }
                | FilesOp::TrashPage { .. }
                | FilesOp::HashInUse { .. }
                | FilesOp::ThumbGet { .. }
                | FilesOp::StoreGet
                | FilesOp::BlobPage { .. }
                | FilesOp::HasBlobs
        )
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
    /// The answer of `ThumbGet`.
    Thumb(Option<Option<(String, u64)>>),
    /// The answer of `ThumbDone`: true when the row of (`hash`, `size`) exists after the op.
    ThumbStored(bool),
    /// The answer of `StoreGet`.
    Store(Option<String>),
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
    // The last row of a blob takes its thumbnails with it: their blobs go to the trash in the same transaction.
    let kept: bool = conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM _files WHERE hash = ?1)")?.query_row([&hash], |row| row.get(0))?;
    if !kept {
        let thumbs: Vec<Option<String>> = conn
            .prepare_cached("DELETE FROM _file_thumbs WHERE hash = ?1 RETURNING thumb_hash")?
            .query_map([&hash], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for thumb in thumbs.into_iter().flatten() {
            conn.prepare_cached("INSERT OR IGNORE INTO _file_trash (hash, at) VALUES (?1, ?2)")?
                .execute(rusqlite::params![thumb, now_ms])?;
        }
    }
    Ok(true)
}

/// The most hashes that one `BlobPage` gives: a larger `limit` gives this many.
pub const BLOB_PAGE_MAX: usize = 1000;

/// A thumbnail size text: `<w>x<h>` of 1 to 4 digits each side (the schema checks the rest).
///
/// # Errors
/// `invalid_row` for any other text.
pub fn check_size(size: &str) -> Result<(), DbError> {
    let side = |text: &str| (1..=4).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    if size.split_once('x').is_some_and(|(width, height)| side(width) && side(height)) {
        return Ok(());
    }
    Err(fail("invalid_row", "a thumbnail size is <width>x<height> of 1 to 4 digits each".into()))
}

fn thumb_get(conn: &Connection, hash: &str, size: &str) -> Result<FilesAnswer, DbError> {
    check_hash(hash)?;
    check_size(size)?;
    let found: Option<(Option<String>, Option<i64>)> = conn
        .prepare_cached("SELECT thumb_hash, bytes FROM _file_thumbs WHERE hash = ?1 AND size = ?2")
        .and_then(|mut statement| {
            statement.query_row([hash, size], |row| Ok((row.get(0)?, row.get(1)?))).map(Some).or_else(none_for_no_rows)
        })
        .map_err(|error| storage(&error))?;
    let answer = match found {
        None => None,
        Some((Some(thumb), Some(bytes))) => {
            let bytes = u64::try_from(bytes).map_err(|_| fail("storage", "a thumbnail has a negative length".into()))?;
            Some(Some((thumb, bytes)))
        }
        Some(_) => Some(None),
    };
    Ok(FilesAnswer::Thumb(answer))
}

fn thumb_done(conn: &Connection, hash: &str, size: &str, thumb: Option<&(String, u64)>, now_ms: i64) -> Result<FilesAnswer, DbError> {
    check_hash(hash)?;
    check_size(size)?;
    let (thumb_hash, bytes) = match thumb {
        Some((thumb_hash, bytes)) => {
            check_hash(thumb_hash)?;
            let bytes = i64::try_from(*bytes).map_err(|_| fail("invalid_row", "a thumbnail length is at most i64::MAX".into()))?;
            (Some(thumb_hash.as_str()), Some(bytes))
        }
        None => (None, None),
    };
    conn.prepare_cached(
        "INSERT INTO _file_thumbs (hash, size, thumb_hash, bytes, at) SELECT ?1, ?2, ?3, ?4, ?5 \
         WHERE EXISTS (SELECT 1 FROM _files WHERE hash = ?1) ON CONFLICT (hash, size) DO NOTHING",
    )
    .and_then(|mut statement| statement.execute(rusqlite::params![hash, size, thumb_hash, bytes, now_ms]))
    .map_err(|error| storage(&error))?;
    let stored = conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM _file_thumbs WHERE hash = ?1 AND size = ?2)")
        .and_then(|mut statement| statement.query_row([hash, size], |row| row.get(0)))
        .map_err(|error| storage(&error))?;
    Ok(FilesAnswer::ThumbStored(stored))
}

fn store_get(conn: &Connection) -> Result<FilesAnswer, DbError> {
    let identity = conn
        .prepare_cached("SELECT identity FROM _file_store WHERE id = 1")
        .and_then(|mut statement| statement.query_row([], |row| row.get(0)).map(Some).or_else(none_for_no_rows))
        .map_err(|error| storage(&error))?;
    Ok(FilesAnswer::Store(identity))
}

fn store_set(conn: &Connection, identity: &str, now_ms: i64) -> Result<FilesAnswer, DbError> {
    if StoreIdentity::parse(identity).is_none() {
        return Err(fail("invalid_row", "a store identity is `local` or `s3 <endpoint> <bucket> <prefix>`".into()));
    }
    conn.prepare_cached(
        "INSERT INTO _file_store (id, identity, at) VALUES (1, ?1, ?2) \
         ON CONFLICT (id) DO UPDATE SET identity = excluded.identity, at = excluded.at",
    )
    .and_then(|mut statement| statement.execute(rusqlite::params![identity, now_ms]))
    .map_err(|error| storage(&error))?;
    Ok(FilesAnswer::Done)
}

fn blob_page(conn: &Connection, after: Option<&str>, limit: usize) -> Result<FilesAnswer, DbError> {
    let hashes = blob_page_on(conn, after, limit).map_err(|error| storage(&error))?;
    Ok(FilesAnswer::Hashes(hashes))
}

/// The query of `FilesOp::BlobPage` on a connection of the caller (a copy of the database, ruling 12 of 1e-6): the
/// distinct hashes of `_files.hash` and `_file_thumbs.thumb_hash` above `after`, in order, at most `limit` (and
/// [`BLOB_PAGE_MAX`]). It only reads.
///
/// # Errors
/// `after` is not a hash, or SQLite failed.
pub fn blob_page_on(conn: &Connection, after: Option<&str>, limit: usize) -> rusqlite::Result<Vec<String>> {
    if let Some(after) = after
        && check_hash(after).is_err()
    {
        let reason = std::io::Error::new(std::io::ErrorKind::InvalidInput, "a file hash is 64 lower-case hex characters");
        return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(reason)));
    }
    let limit = i64::try_from(limit.min(BLOB_PAGE_MAX)).unwrap_or(i64::MAX);
    conn.prepare_cached(
        "SELECT hash FROM (SELECT hash FROM _files UNION SELECT thumb_hash FROM _file_thumbs WHERE thumb_hash IS NOT NULL) \
         WHERE hash > ?1 ORDER BY hash LIMIT ?2",
    )
    .and_then(|mut statement| statement.query_map(rusqlite::params![after.unwrap_or(""), limit], |row| row.get(0))?.collect())
}

fn has_blobs(conn: &Connection) -> Result<FilesAnswer, DbError> {
    let any = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM _files) OR EXISTS (SELECT 1 FROM _file_thumbs WHERE thumb_hash IS NOT NULL) \
             OR EXISTS (SELECT 1 FROM _file_trash)",
        )
        .and_then(|mut statement| statement.query_row([], |row| row.get(0)))
        .map_err(|error| storage(&error))?;
    Ok(FilesAnswer::InUse(any))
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

/// Inserts the unattached row `id` from the row of `source`, in the one statement that reads it: a source that is gone
/// inserts no row, so the new row never names a blob that no row held. With `owner`, the new row is that user's.
fn duplicate(conn: &Connection, source: &str, id: &str, owner: Option<&str>, now_ms: i64) -> Result<FileRecord, DbError> {
    let inserted = conn
        .prepare_cached(
            "INSERT INTO _files (id, hash, size, type, name, owner, public, created_at) \
             SELECT ?1, hash, size, type, name, COALESCE(?4, owner), 0, ?2 FROM _files WHERE id = ?3",
        )
        .and_then(|mut statement| statement.execute(rusqlite::params![id, now_ms, source, owner]))
        .map_err(|error| storage(&error))?;
    if inserted == 0 {
        return Err(fail("not_found", format!("no file {source}")));
    }
    get(conn, id)?.ok_or_else(|| fail("storage", format!("the new file {id} has no row")))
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
        FilesOp::Duplicate { source, id, owner } => duplicate(conn, source, id, owner.as_deref(), now_ms).map(FilesAnswer::Created),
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
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM _files WHERE hash = ?1) OR EXISTS (SELECT 1 FROM _file_thumbs WHERE thumb_hash = ?1)",
                )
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
        FilesOp::ThumbGet { hash, size } => thumb_get(conn, hash, size),
        FilesOp::ThumbDone { hash, size, thumb } => thumb_done(conn, hash, size, thumb.as_ref(), now_ms),
        FilesOp::StoreGet => store_get(conn),
        FilesOp::StoreSet { identity } => store_set(conn, identity, now_ms),
        FilesOp::BlobPage { after, limit } => {
            if let Some(after) = after {
                check_hash(after)?;
            }
            blob_page(conn, after.as_deref(), *limit)
        }
        FilesOp::HasBlobs => has_blobs(conn),
        FilesOp::ThumbDrop { thumb_hash } => {
            check_hash(thumb_hash)?;
            conn.prepare_cached("DELETE FROM _file_thumbs WHERE thumb_hash = ?1 AND NOT EXISTS (SELECT 1 FROM _files WHERE hash = ?1)")
                .and_then(|mut statement| statement.execute([thumb_hash]))
                .map(FilesAnswer::Swept)
                .map_err(|error| storage(&error))
        }
        FilesOp::Trim { before } => trim(conn, *before, now_ms).map(FilesAnswer::Trimmed),
        // The sweep needs the schema: the writer runs it (`files_alone`).
        FilesOp::SweepRefs => Err(fail("storage", "the sweep of references runs on the writer, with the schema".into())),
    }
}
