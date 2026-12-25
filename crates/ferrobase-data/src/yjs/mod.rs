//! The store of Yjs documents (plan 2d-3 Task 6; spec 10.1, 10.2, 11.2, 11.3, 13.3): four core tables that server code and
//! rules cannot reach (their names begin with `_`), the life of a document row with its record row (`settle`), and the
//! store operations of the writer and of the readers (`store`). Every statement is constant text with bound values.
mod settle;
mod store;

pub(crate) use settle::{fill_new, settle, yjs_fields};
pub(crate) use store::{YjsAnswer, YjsOp, append_on, load_for_write_on, version_on, version_state_on, yjs_alone};

use rusqlite::{Connection, OptionalExtension};

use crate::names::{CollectionName, RowId, UserId};
use crate::scalar::User;

/// Why a document step of a migration failed.
#[derive(Debug, thiserror::Error)]
pub enum DocumentsError {
    /// The document id of a row is the id of a document of another row or field (review I3b): the step never skips it.
    #[error("the document id {document} of the row {record} is the id of a document of another row or field")]
    Taken {
        /// The row.
        record: String,
        /// The document id.
        document: String,
    },
    /// SQLite failed.
    #[error("a statement of the document step failed")]
    Storage(#[from] rusqlite::Error),
}

/// True when the database has the tables of the store: a scratch database of the migration tools has none, and has no
/// document.
fn has_store(conn: &Connection) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_yjs_documents')")?
        .query_row([], |row| row.get(0))
}

/// The step of a migration that adds a `yjs` field to a collection (controller ruling, 2026-12-22): each row gets the
/// `_yjs_documents` row of its document. The SQL of the migration gave each row its own id; the migration runner reads
/// the pairs `(record, document)` of the field after the SQL and gives them here. A row whose document row exists with
/// the same collection, record and field is skipped (a second run of the step); a document id that another row or field
/// has is an error, never a silent skip. Runs in the transaction of the migration. Gives the count of rows made; 0 on a
/// database with no store (a scratch database). Every statement is constant text with bound values.
///
/// # Errors
///
/// [`DocumentsError::Taken`] for a document id of another document; SQLite's error.
pub fn make_documents(
    conn: &Connection,
    collection: &CollectionName,
    field: &str,
    rows: &[(String, String)],
    now_ms: i64,
) -> Result<usize, DocumentsError> {
    if !has_store(conn)? {
        return Ok(0);
    }
    let collection = collection.to_string();
    let mut made = 0;
    for (record, document) in rows {
        let owner: Option<(String, String, String)> = conn
            .prepare_cached("SELECT collection, record, field FROM _yjs_documents WHERE id = ?1")?
            .query_row([document], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        match owner {
            Some(owner) if owner == (collection.clone(), record.clone(), field.to_string()) => {}
            Some(_) => return Err(DocumentsError::Taken { record: record.clone(), document: document.clone() }),
            None => {
                made += conn
                    .prepare_cached("INSERT INTO _yjs_documents (id, collection, record, field, created_at) VALUES (?1, ?2, ?3, ?4, ?5)")?
                    .execute(rusqlite::params![document, collection, record, field, now_ms])?;
            }
        }
    }
    Ok(made)
}

/// The step of a migration that drops a `yjs` field, alone or with its collection (review I4): the documents of the
/// field are deleted with their updates, checkpoints and versions. Gives the count of documents deleted; 0 on a database
/// with no store. Every statement is constant text with bound values.
///
/// # Errors
///
/// SQLite's error.
pub fn drop_documents(conn: &Connection, collection: &CollectionName, field: &str) -> rusqlite::Result<usize> {
    if !has_store(conn)? {
        return Ok(0);
    }
    let collection = collection.to_string();
    for sql in [
        "DELETE FROM _yjs_updates WHERE document IN (SELECT id FROM _yjs_documents WHERE collection = ?1 AND field = ?2)",
        "DELETE FROM _yjs_checkpoints WHERE document IN (SELECT id FROM _yjs_documents WHERE collection = ?1 AND field = ?2)",
        "DELETE FROM _yjs_versions WHERE document IN (SELECT id FROM _yjs_documents WHERE collection = ?1 AND field = ?2)",
    ] {
        conn.prepare_cached(sql)?.execute(rusqlite::params![collection, field])?;
    }
    conn.prepare_cached("DELETE FROM _yjs_documents WHERE collection = ?1 AND field = ?2")?.execute(rusqlite::params![collection, field])
}

/// The step of a migration that renames a `yjs` field or its collection (review I4): the documents of the field move to
/// the new name, with their ids and content. Gives the count of documents moved; 0 on a database with no store.
///
/// # Errors
///
/// SQLite's error, such as a document row that the new name has already.
pub fn move_documents(conn: &Connection, from: (&CollectionName, &str), to: (&CollectionName, &str)) -> rusqlite::Result<usize> {
    if !has_store(conn)? {
        return Ok(0);
    }
    conn.prepare_cached("UPDATE _yjs_documents SET collection = ?3, field = ?4 WHERE collection = ?1 AND field = ?2")?
        .execute(rusqlite::params![from.0.to_string(), from.1, to.0.to_string(), to.1])
}

/// The DDL of the four tables (spec 10.2), run by the writer at open after the tables of files.
pub(crate) const YJS_DDL: &str = "
CREATE TABLE IF NOT EXISTS _yjs_documents (
    id TEXT PRIMARY KEY,
    collection TEXT NOT NULL,
    record TEXT NOT NULL,
    field TEXT NOT NULL,
    seq INTEGER NOT NULL DEFAULT 0,
    checkpoint_seq INTEGER NOT NULL DEFAULT 0,
    log_bytes INTEGER NOT NULL DEFAULT 0,
    log_rows INTEGER NOT NULL DEFAULT 0,
    text_seq INTEGER NOT NULL DEFAULT 0,
    notified_seq INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    UNIQUE (collection, record, field)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_updates (
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (document, seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_checkpoints (
    document TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    state BLOB NOT NULL,
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS _yjs_versions (
    id TEXT PRIMARY KEY,
    document TEXT NOT NULL,
    seq INTEGER NOT NULL,
    state BLOB NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('manual', 'auto', 'before_apply', 'before_restore')),
    label TEXT,
    created_by TEXT,
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
";

/// The id of a Yjs document: a ULID text, the value of the `yjs` field of its row.
pub type DocumentId = RowId;

/// The field of a row that holds a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocTarget {
    /// The collection of the row.
    pub collection: CollectionName,
    /// The id of the row.
    pub record: RowId,
    /// The `yjs` field.
    pub field: String,
}

/// A document as one read transaction saw it: its row, its checkpoint and the log after the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The id of the document.
    pub document: DocumentId,
    /// The field that holds it.
    pub target: DocTarget,
    /// The document sequence: the number of the last batch.
    pub seq: u64,
    /// The last sequence that the checkpoint covers (0: none).
    pub checkpoint_seq: u64,
    /// The state of the checkpoint, when there is one.
    pub checkpoint: Option<Vec<u8>>,
    /// The batches after the checkpoint, in order: (seq, merged update).
    pub log: Vec<(u64, Vec<u8>)>,
    /// The bytes of the log.
    pub log_bytes: u64,
    /// The rows of the log.
    pub log_rows: u64,
    /// The sequence that the derived text holds.
    pub text_seq: u64,
    /// The sequence up to which the after-append trigger ran.
    pub notified_seq: u64,
}

/// The after-append trigger of one `yjs` field, as the server code registered it (`ServerCode::yjs_triggers`, spec
/// 15.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YjsTrigger {
    /// The collection of the field, of the package that registered the trigger.
    pub collection: CollectionName,
    /// The `yjs` field.
    pub field: String,
    /// The pause after the last append; `None` for `yjs.appendDelayMs`.
    pub delay: Option<std::time::Duration>,
}

/// The name of the job of the trigger of `field` of `collection`. It has a `/`, which `jobs.define` refuses, so no other
/// job has it (ruling 18).
#[must_use]
pub fn trigger_job_name(collection: &CollectionName, field: &str) -> String {
    format!("yjs:{collection}.{field}")
}

/// The marks of a document (`Database::yjs_text_state`): for the derived text and for the after-append trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextState {
    /// The field that holds the document.
    pub target: DocTarget,
    /// The document sequence: the number of the last batch.
    pub seq: u64,
    /// The sequence that the derived text holds.
    pub text_seq: u64,
    /// The sequence up to which the after-append trigger ran.
    pub notified_seq: u64,
}

/// The share of a batch of a share connection (spec 14.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSource {
    /// The collection of the share rows.
    pub collection: CollectionName,
    /// The id of the share row.
    pub id: RowId,
    /// The document that the share credential names.
    pub document: DocTarget,
    /// True when the share credential gives the edit role.
    pub edit: bool,
}

/// Who sent the updates of a batch: users (each checked with the update rule) or a share row, or the server.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchSource {
    /// The users of the batch: the update rule of the row must pass for each.
    Users(Vec<User>),
    /// A share link (spec 14.5): its row must exist, the share must name the document of the batch, and give the edit
    /// role. Boxed: the share data is large, and an `AppendBatch` is in `TxRequest` (review I2).
    Share(Box<ShareSource>),
    /// Server code. With `notify_from: Some(s)`, a document whose `notified_seq` is `s` moves its mark to the new
    /// sequence (the append of the after-append trigger, ruling 19).
    Server {
        /// The `notified_seq` that the trigger read.
        notify_from: Option<u64>,
    },
}

/// One batch of updates of one document.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendBatch {
    /// The document.
    pub document: DocumentId,
    /// The updates of the batch, merged into one update.
    pub data: Vec<u8>,
    /// Who sent them.
    pub source: BatchSource,
    /// The sequence that the sender expects the document to have, when it expects one.
    pub expect_seq: Option<u64>,
    /// A version of the state before the batch, to write first.
    pub version: Option<VersionWrite>,
    /// The database id that the sender built the batch for, when the batch holds that id's server client id (a restore):
    /// the batch is refused when the database id is another one at the commit (a data step changed it).
    pub database_id: Option<u64>,
}

/// The version that a batch writes first, in its transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionWrite {
    /// The id of the version.
    pub id: String,
    /// The full state before the batch.
    pub state: Vec<u8>,
    /// The kind: `before_apply` or `before_restore`.
    pub kind: VersionKind,
    /// The label.
    pub label: Option<String>,
}

/// Why a batch was left out. A refused batch leaves no row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendRefusal {
    /// A user of the batch fails the update rule, or the share row is gone.
    NotAllowed,
    /// The document or its row is gone.
    Gone,
    /// The document sequence is not `expect_seq`.
    Stale {
        /// The document sequence.
        seq: u64,
    },
    /// The `before_apply` version of the batch has the id of a version that exists (code `conflict`). Only this batch is
    /// left out (ruling 13).
    VersionTaken,
    /// The database id is not the one of [`AppendBatch::database_id`] (code `storage`: the sender can build it again).
    DatabaseChanged,
}

/// The outcome of one batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    /// The document.
    pub document: DocumentId,
    /// The new sequence, or why the batch was left out.
    pub outcome: Result<u64, AppendRefusal>,
}

/// The store notice of `Options::on_yjs_append`: gets the outcomes of the Yjs batches of a committed transaction.
pub type OnYjsAppend = Box<dyn Fn(&[Appended]) + Send>;

/// The end of a compaction: whether it wrote, and the log counters of the document after its transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compacted {
    /// False when the `seq` of the compaction was below the checkpoint: nothing was written.
    pub written: bool,
    /// The bytes of the log after the checkpoint.
    pub log_bytes: u64,
    /// The rows of the log after the checkpoint.
    pub log_rows: u64,
}

/// The state of a document at a sequence: the checkpoint state, if any, and the log updates after it.
pub type StateAt = (Option<Vec<u8>>, Vec<Vec<u8>>);

/// The kind of a version row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionKind {
    /// Made by a user or by server code.
    Manual,
    /// Made by an automatic rule.
    Auto,
    /// Made before a server-code apply.
    BeforeApply,
    /// Made before a restore.
    BeforeRestore,
}

impl VersionKind {
    /// The text of the kind in `_yjs_versions`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            VersionKind::Manual => "manual",
            VersionKind::Auto => "auto",
            VersionKind::BeforeApply => "before_apply",
            VersionKind::BeforeRestore => "before_restore",
        }
    }

    /// The kind of a text of `_yjs_versions`.
    #[must_use]
    pub fn parse(text: &str) -> Option<VersionKind> {
        match text {
            "manual" => Some(VersionKind::Manual),
            "auto" => Some(VersionKind::Auto),
            "before_apply" => Some(VersionKind::BeforeApply),
            "before_restore" => Some(VersionKind::BeforeRestore),
            _ => None,
        }
    }
}

/// One version of a document, with no state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionRow {
    /// The id of the version.
    pub id: String,
    /// The document sequence that the state holds.
    pub seq: u64,
    /// The kind.
    pub kind: VersionKind,
    /// The label.
    pub label: Option<String>,
    /// The user who made it.
    pub created_by: Option<UserId>,
    /// The time it was made (ms).
    pub created_at: i64,
}

/// A failure of a store operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// No `_yjs_documents` row has the id. Code `unknown_document`.
    #[error("no document has the id \"{0}\"")]
    UnknownDocument(DocumentId),
    /// No checkpoint, log or version holds the sequence. Code `not_retained`.
    #[error("the document holds no state at the sequence {0}")]
    NotRetained(u64),
    /// No version of the document has the id. Code `not_found`.
    #[error("the document has no version \"{0}\"")]
    UnknownVersion(String),
    /// A version with the id exists already. Code `conflict`.
    #[error("a version with the id \"{0}\" exists already")]
    VersionTaken(String),
    /// The app is read-only. Code `read_only`.
    #[error("the app is read-only")]
    ReadOnly,
    /// The writer has stopped. Code `server_busy`.
    #[error("the server is busy")]
    Busy,
    /// A store write was called from the writer thread itself: it would wait for an answer that only it can give. Code
    /// `server_error`.
    #[error("the Yjs store was called from the writer thread; the call would wait for itself")]
    OnWriterThread,
    /// A failure of SQLite, or a value out of range. Code `storage`.
    #[error("the store failed: {0}")]
    Storage(String),
}

impl StoreError {
    /// The error code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            StoreError::UnknownDocument(_) => "unknown_document",
            StoreError::NotRetained(_) => "not_retained",
            StoreError::UnknownVersion(_) => "not_found",
            StoreError::VersionTaken(_) => "conflict",
            StoreError::ReadOnly => "read_only",
            StoreError::Busy => "server_busy",
            StoreError::OnWriterThread => "server_error",
            StoreError::Storage(_) => "storage",
        }
    }
}

/// A failure of SQLite as a store error.
pub(crate) fn storage(error: impl std::fmt::Display) -> StoreError {
    StoreError::Storage(error.to_string())
}

/// A sequence of the store as a stored integer.
pub(crate) fn stored(seq: u64) -> Result<i64, StoreError> {
    i64::try_from(seq).map_err(|_| StoreError::Storage(format!("the sequence {seq} is out of range")))
}

/// A stored integer as a sequence or a count.
pub(crate) fn unsigned(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::Storage(format!("the stored value {value} is negative")))
}

/// The fault of `Options::yjs_append_fault` (test-support): the `nth` `yjs_append` transaction after
/// `Database::mark_yjs_append_fault` (from 1) rolls back with `storage`, one time.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YjsAppendFault {
    /// The number of the transaction after the mark that fails.
    pub nth: u64,
}

/// The count of the fault since its mark (test-support): `None` until the mark and after the fault ran.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub(crate) struct FaultCount(std::sync::Mutex<Option<u64>>);

#[cfg(any(test, feature = "test-support"))]
impl FaultCount {
    /// Sets the count to 0 and arms the fault.
    pub(crate) fn mark(&self) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(0);
    }

    /// Counts one transaction; true when it is the `nth` after the mark (the fault is then disarmed).
    pub(crate) fn hit(&self, nth: u64) -> bool {
        let mut count = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(seen) = count.as_mut() else { return false };
        *seen += 1;
        if *seen == nth {
            *count = None;
            return true;
        }
        false
    }
}
