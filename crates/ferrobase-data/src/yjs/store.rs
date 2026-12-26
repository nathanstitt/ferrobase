//! The store operations (plan 2d-3 Task 6; rulings 12-14 and 19): the writes run on the writer, each in its own small
//! transaction with no commit sequence and no `on_commit`; the reads run on a reader, each in one read transaction.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use super::{
    AppendBatch, AppendRefusal, Appended, BatchSource, Compacted, DocTarget, DocumentId, Loaded, ShareSource, StoreError, TextState,
    VersionKind, VersionRow, storage, stored, unsigned,
};
use crate::authority::{CheckOperation, check_on};
use crate::database::{Database, QueryError, read_database_id, read_row};
use crate::names::{CollectionName, RowId, UserId};
use crate::scalar::{Row, User, Value};
use crate::schema::Schema;

/// A write of the store, as a command of the writer.
pub(crate) enum YjsOp {
    /// `Database::yjs_append`.
    Append(Vec<AppendBatch>),
    /// `Database::yjs_compact`.
    Compact { document: DocumentId, seq: u64, state: Vec<u8> },
    /// `Database::yjs_create_version`; with a `user`, `Database::yjs_create_version_for`.
    CreateVersion { document: DocumentId, row: VersionRow, state: Vec<u8>, user: Option<User> },
    /// `Database::yjs_delete_version`; with a `user`, `Database::yjs_delete_version_for`.
    DeleteVersion { document: DocumentId, id: String, user: Option<User> },
    /// `Database::yjs_mark_notified`.
    MarkNotified { document: DocumentId, seq: u64 },
    /// `Database::yjs_mark_text`.
    MarkText { document: DocumentId, seq: u64 },
}

/// The answer of a [`YjsOp`].
pub(crate) enum YjsAnswer {
    /// The outcome of each batch, in order.
    Appended(Vec<Appended>),
    /// A write with no result.
    Done,
    /// The user of a version write does not pass the update rule of the row, or the row is gone: nothing was written.
    Refused(AppendRefusal),
    /// Whether a delete found its row.
    Deleted(bool),
    /// The end of a compaction.
    Compacted(Compacted),
}

/// The row of a document: its target and its counters.
struct DocumentRow {
    target: (String, String, String),
    seq: u64,
    checkpoint_seq: u64,
    log_bytes: u64,
    log_rows: u64,
    text_seq: u64,
    notified_seq: u64,
}

/// The row of `document`, or `None`.
fn document_row(conn: &Connection, document: &str) -> Result<Option<DocumentRow>, StoreError> {
    let row = conn
        .prepare_cached(
            "SELECT collection, record, field, seq, checkpoint_seq, log_bytes, log_rows, text_seq, notified_seq
             FROM _yjs_documents WHERE id = ?1",
        )
        .and_then(|mut statement| {
            statement
                .query_row([document], |row| {
                    Ok((
                        (row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?),
                        [row.get::<_, i64>(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?],
                    ))
                })
                .optional()
        })
        .map_err(storage)?;
    let Some((target, [seq, checkpoint_seq, log_bytes, log_rows, text_seq, notified_seq])) = row else { return Ok(None) };
    Ok(Some(DocumentRow {
        target,
        seq: unsigned(seq)?,
        checkpoint_seq: unsigned(checkpoint_seq)?,
        log_bytes: unsigned(log_bytes)?,
        log_rows: unsigned(log_rows)?,
        text_seq: unsigned(text_seq)?,
        notified_seq: unsigned(notified_seq)?,
    }))
}

/// The row of `document`, or `unknown_document`.
fn known(conn: &Connection, document: &DocumentId) -> Result<DocumentRow, StoreError> {
    document_row(conn, document.as_str())?.ok_or_else(|| StoreError::UnknownDocument(document.clone()))
}

/// The stored parts of `document`, in the open transaction of `conn`.
fn load_on(conn: &Connection, document: &DocumentId) -> Result<Loaded, StoreError> {
    let row = known(conn, document)?;
    let checkpoint = checkpoint_of(conn, document.as_str())?.map(|(_, state)| state);
    let log = log_of(conn, document.as_str(), row.checkpoint_seq, row.seq)?;
    Ok(Loaded {
        document: document.clone(),
        target: target_of(row.target)?,
        seq: row.seq,
        checkpoint_seq: row.checkpoint_seq,
        checkpoint,
        log,
        log_bytes: row.log_bytes,
        log_rows: row.log_rows,
        text_seq: row.text_seq,
        notified_seq: row.notified_seq,
    })
}

/// The stored parts of the document of `target` in an open write transaction ([`crate::TxRequest::YjsLoad`]), for a
/// caller that must have the update right: `NotAllowed` when `user` fails the update rule of the row, `Gone` when the
/// row or its document is not there.
pub(crate) fn load_for_write_on(
    conn: &Connection,
    schema: &Schema,
    target: &DocTarget,
    user: Option<&User>,
) -> Result<Result<Loaded, AppendRefusal>, StoreError> {
    let stored_target = (target.collection.to_string(), target.record.as_str().to_string(), target.field.clone());
    if let Some(user) = user
        && let Some(refusal) = refusal_of(conn, schema, &stored_target, &BatchSource::Users(vec![user.clone()]))?
    {
        return Ok(Err(refusal));
    }
    let found: Option<String> = conn
        .prepare_cached("SELECT id FROM _yjs_documents WHERE collection = ?1 AND record = ?2 AND field = ?3")
        .and_then(|mut statement| statement.query_row([&stored_target.0, &stored_target.1, &stored_target.2], |row| row.get(0)).optional())
        .map_err(storage)?;
    let Some(document) = found else { return Ok(Err(AppendRefusal::Gone)) };
    Ok(Ok(load_on(conn, &DocumentId::from(document.as_str()))?))
}

/// Writes a version of a document in the open transaction of `conn` ([`crate::TxRequest::YjsVersion`]).
pub(crate) fn version_on(conn: &Connection, document: &DocumentId, row: &VersionRow, state: &[u8]) -> Result<(), StoreError> {
    known(conn, document)?;
    let by = row.created_by.as_ref().map(UserId::as_str);
    insert_version(conn, document.as_str(), &row.id, (row.seq, state), (row.kind, row.label.as_deref(), by), row.created_at)
}

/// The target of a stored row; a collection that does not parse is a fault of the store.
fn target_of((collection, record, field): (String, String, String)) -> Result<DocTarget, StoreError> {
    let collection = CollectionName::parse(&collection).map_err(storage)?;
    Ok(DocTarget { collection, record: RowId::from(record), field })
}

/// Whether the source of a batch may write the document of `target`: `None` when it may, else the refusal.
fn refusal_of(
    conn: &Connection,
    schema: &Schema,
    target: &(String, String, String),
    source: &BatchSource,
) -> Result<Option<AppendRefusal>, StoreError> {
    match source {
        BatchSource::Server => Ok(None),
        // A batch with no user has no one whose right the rule could check: it is refused, never let pass.
        BatchSource::Users(users) if users.is_empty() => Ok(Some(AppendRefusal::NotAllowed)),
        BatchSource::Users(users) => {
            let Ok(collection) = CollectionName::parse(&target.0) else { return Ok(Some(AppendRefusal::Gone)) };
            let Some(spec) = schema.collections.get(&collection) else { return Ok(Some(AppendRefusal::Gone)) };
            let id = RowId::from(target.1.as_str());
            // The row with full authority: a row that is gone is `Gone` for each user.
            if read_row(conn, &collection, spec, &id).map_err(storage)?.is_none() {
                return Ok(Some(AppendRefusal::Gone));
            }
            let record: Row = [("id".to_string(), Value::Text(target.1.clone()))].into_iter().collect();
            for user in users {
                if !check_on(conn, schema, user, CheckOperation::Update, &collection, &record, None).map_err(storage)? {
                    return Ok(Some(AppendRefusal::NotAllowed));
                }
            }
            Ok(None)
        }
        BatchSource::Share(share) => {
            let ShareSource { collection, id, document, edit } = share.as_ref();
            // The credential binds the share to one document and one role (Task 6 review M6): a share of another
            // document, or of the read role, writes nothing, also when its row exists.
            if !edit || target_of(target.clone())? != *document {
                return Ok(Some(AppendRefusal::NotAllowed));
            }
            let Some(spec) = schema.collections.get(collection) else { return Ok(Some(AppendRefusal::NotAllowed)) };
            let found = read_row(conn, collection, spec, id).map_err(storage)?;
            Ok(found.is_none().then_some(AppendRefusal::NotAllowed))
        }
    }
}

/// One batch on the open transaction of `conn` (spec 11.2 step 5): the document, the right of its source, `expect_seq`,
/// the `before_apply` version, and the update row and the counters. A refused batch writes nothing.
///
/// # Errors
///
/// `storage` for SQLite; the caller's transaction then rolls back.
pub(crate) fn append_on(
    conn: &Connection,
    schema: &Schema,
    batch: &AppendBatch,
    now_ms: i64,
) -> Result<Result<u64, AppendRefusal>, StoreError> {
    let Some(row) = document_row(conn, batch.document.as_str())? else { return Ok(Err(AppendRefusal::Gone)) };
    if let Some(refusal) = refusal_of(conn, schema, &row.target, &batch.source)? {
        return Ok(Err(refusal));
    }
    if batch.expect_seq.is_some_and(|expected| expected != row.seq) {
        return Ok(Err(AppendRefusal::Stale { seq: row.seq }));
    }
    if let Some(built_for) = batch.database_id
        && built_for != read_database_id(conn).map_err(storage)?
    {
        return Ok(Err(AppendRefusal::DatabaseChanged));
    }
    if let Some(version) = &batch.version {
        // A batch with a version is a server append or a restore: it has one user, or none.
        let created_by = match &batch.source {
            BatchSource::Users(users) => users.first().map(|user| user.id.as_str()),
            BatchSource::Server | BatchSource::Share(_) => None,
        };
        let inserted = insert_version(
            conn,
            batch.document.as_str(),
            &version.id,
            (row.seq, &version.state),
            (version.kind, version.label.as_deref(), created_by),
            now_ms,
        );
        match inserted {
            Ok(()) => {}
            // The failed statement wrote nothing, and the transaction goes on: only this batch is left out.
            Err(StoreError::VersionTaken(_)) => return Ok(Err(AppendRefusal::VersionTaken)),
            Err(error) => return Err(error),
        }
    }
    let next = row.seq + 1;
    let length = i64::try_from(batch.data.len()).map_err(storage)?;
    conn.prepare_cached("INSERT INTO _yjs_updates (document, seq, data) VALUES (?1, ?2, ?3)")
        .and_then(|mut statement| statement.execute(rusqlite::params![batch.document.as_str(), stored(next)?, batch.data]))
        .map_err(storage)?;
    conn.prepare_cached("UPDATE _yjs_documents SET seq = ?2, log_bytes = log_bytes + ?3, log_rows = log_rows + 1 WHERE id = ?1")
        .and_then(|mut statement| statement.execute(rusqlite::params![batch.document.as_str(), stored(next)?, length]))
        .map_err(storage)?;
    Ok(Ok(next))
}

/// [`refusal_of`] for the user of a version write; none for full authority.
fn refusal_of_user(
    conn: &Connection,
    schema: &Schema,
    target: &(String, String, String),
    user: Option<User>,
) -> Result<Option<AppendRefusal>, StoreError> {
    match user {
        Some(user) => refusal_of(conn, schema, target, &BatchSource::Users(vec![user])),
        None => Ok(None),
    }
}

/// The sequence and the state of the version `id` of `document`.
pub(crate) fn version_state_on(conn: &Connection, document: &DocumentId, id: &str) -> Result<(u64, Vec<u8>), StoreError> {
    known(conn, document)?;
    let found = conn
        .prepare_cached("SELECT seq, state FROM _yjs_versions WHERE document = ?1 AND id = ?2")
        .and_then(|mut statement| {
            statement
                .query_row(rusqlite::params![document.as_str(), id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))
                .optional()
        })
        .map_err(storage)?;
    let (seq, state) = found.ok_or_else(|| StoreError::UnknownVersion(id.to_string()))?;
    Ok((unsigned(seq)?, state))
}

/// Inserts a version row: (`seq`, `state`), (`kind`, `label`, `created_by`).
fn insert_version(
    conn: &Connection,
    document: &str,
    id: &str,
    (seq, state): (u64, &[u8]),
    (kind, label, created_by): (VersionKind, Option<&str>, Option<&str>),
    created_at: i64,
) -> Result<(), StoreError> {
    let inserted = conn
        .prepare_cached(
            "INSERT INTO _yjs_versions (id, document, seq, state, kind, label, created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .and_then(|mut statement| {
            statement.execute(rusqlite::params![id, document, stored(seq)?, state, kind.as_str(), label, created_by, created_at])
        });
    match inserted {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => {
            Err(StoreError::VersionTaken(id.to_string()))
        }
        Err(error) => Err(storage(error)),
    }
}

impl From<StoreError> for rusqlite::Error {
    /// A store error inside a statement closure: only `stored` gives one there (a value out of range).
    fn from(error: StoreError) -> rusqlite::Error {
        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
    }
}

/// The small write transaction of a store write on the writer. `fault` (test-support) rolls the transaction back with
/// `storage` after its work. `hold` (test-support) runs just before the commit (`Options::yjs_append_hold`).
pub(crate) fn yjs_alone(
    conn: &mut Connection,
    schema: &Schema,
    op: YjsOp,
    now_ms: i64,
    fault: bool,
    hold: Option<Box<dyn FnOnce() + Send>>,
) -> Result<YjsAnswer, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
    let answer = match op {
        YjsOp::Append(batches) => {
            let mut appended = Vec::with_capacity(batches.len());
            for batch in &batches {
                let outcome = append_on(&tx, schema, batch, now_ms)?;
                appended.push(Appended { document: batch.document.clone(), outcome });
            }
            YjsAnswer::Appended(appended)
        }
        YjsOp::Compact { document, seq, state } => {
            let row = known(&tx, &document)?;
            // A compaction at a seq below the checkpoint (a late one) would move the checkpoint back over rows that a
            // later compaction pruned already: it writes nothing (Task 10 review C-1).
            if seq < row.checkpoint_seq {
                tx.commit().map_err(storage)?;
                return Ok(YjsAnswer::Compacted(Compacted { written: false, log_bytes: row.log_bytes, log_rows: row.log_rows }));
            }
            let at = stored(seq)?;
            tx.prepare_cached(
                "INSERT INTO _yjs_checkpoints (document, seq, state, created_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (document) DO UPDATE SET seq = excluded.seq, state = excluded.state, created_at = excluded.created_at",
            )
            .and_then(|mut statement| statement.execute(rusqlite::params![document.as_str(), at, state, now_ms]))
            .map_err(storage)?;
            tx.prepare_cached("DELETE FROM _yjs_updates WHERE document = ?1 AND seq <= ?2")
                .and_then(|mut statement| statement.execute(rusqlite::params![document.as_str(), at]))
                .map_err(storage)?;
            tx.prepare_cached(
                "UPDATE _yjs_documents SET checkpoint_seq = ?2,
                     log_bytes = (SELECT COALESCE(SUM(length(data)), 0) FROM _yjs_updates WHERE document = ?1),
                     log_rows = (SELECT COUNT(*) FROM _yjs_updates WHERE document = ?1)
                 WHERE id = ?1",
            )
            .and_then(|mut statement| statement.execute(rusqlite::params![document.as_str(), at]))
            .map_err(storage)?;
            let after = known(&tx, &document)?;
            YjsAnswer::Compacted(Compacted { written: true, log_bytes: after.log_bytes, log_rows: after.log_rows })
        }
        YjsOp::CreateVersion { document, row, state, user } => {
            let target = known(&tx, &document)?.target;
            if let Some(refusal) = refusal_of_user(&tx, schema, &target, user)? {
                return Ok(YjsAnswer::Refused(refusal));
            }
            let by = row.created_by.as_ref().map(UserId::as_str);
            insert_version(&tx, document.as_str(), &row.id, (row.seq, &state), (row.kind, row.label.as_deref(), by), row.created_at)?;
            YjsAnswer::Done
        }
        YjsOp::DeleteVersion { document, id, user } => {
            let target = known(&tx, &document)?.target;
            if let Some(refusal) = refusal_of_user(&tx, schema, &target, user)? {
                return Ok(YjsAnswer::Refused(refusal));
            }
            let deleted = tx
                .prepare_cached("DELETE FROM _yjs_versions WHERE document = ?1 AND id = ?2")
                .and_then(|mut statement| statement.execute(rusqlite::params![document.as_str(), id]))
                .map_err(storage)?;
            YjsAnswer::Deleted(deleted > 0)
        }
        YjsOp::MarkNotified { document, seq } => {
            known(&tx, &document)?;
            tx.prepare_cached("UPDATE _yjs_documents SET notified_seq = max(notified_seq, ?2) WHERE id = ?1")
                .and_then(|mut statement| statement.execute(rusqlite::params![document.as_str(), stored(seq)?]))
                .map_err(storage)?;
            YjsAnswer::Done
        }
        YjsOp::MarkText { document, seq } => {
            known(&tx, &document)?;
            tx.prepare_cached("UPDATE _yjs_documents SET text_seq = ?2 WHERE id = ?1")
                .and_then(|mut statement| statement.execute(rusqlite::params![document.as_str(), stored(seq)?]))
                .map_err(storage)?;
            YjsAnswer::Done
        }
    };
    if fault {
        // The transaction is dropped: it rolls back.
        return Err(StoreError::Storage("the injected fault of yjs_append rolled the transaction back".into()));
    }
    if let Some(hold) = hold {
        hold();
    }
    tx.commit().map_err(storage)?;
    Ok(answer)
}

/// A read that failed, as a store error: a read that a stop round stopped is `server_busy`.
fn read_failure(error: QueryError) -> StoreError {
    match error {
        QueryError::Stopped => StoreError::Busy,
        other => StoreError::Storage(other.to_string()),
    }
}

/// The checkpoint of `document`: (seq, state).
fn checkpoint_of(conn: &Connection, document: &str) -> Result<Option<(u64, Vec<u8>)>, StoreError> {
    let row = conn
        .prepare_cached("SELECT seq, state FROM _yjs_checkpoints WHERE document = ?1")
        .and_then(|mut statement| statement.query_row([document], |row| Ok((row.get::<_, i64>(0)?, row.get(1)?))).optional())
        .map_err(storage)?;
    row.map(|(seq, state)| Ok((unsigned(seq)?, state))).transpose()
}

/// The updates of `document` with `after < seq <= upto`, in order.
fn log_of(conn: &Connection, document: &str, after: u64, upto: u64) -> Result<Vec<(u64, Vec<u8>)>, StoreError> {
    let mut statement = conn
        .prepare_cached("SELECT seq, data FROM _yjs_updates WHERE document = ?1 AND seq > ?2 AND seq <= ?3 ORDER BY seq")
        .map_err(storage)?;
    let rows = statement
        .query_map(rusqlite::params![document, stored(after)?, stored(upto)?], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))
        .map_err(storage)?;
    rows.map(|row| {
        let (seq, data) = row.map_err(storage)?;
        Ok((unsigned(seq)?, data))
    })
    .collect()
}

/// The answer of a writer command of the store.
fn written(database: &Database, op: YjsOp) -> Result<YjsAnswer, StoreError> {
    database.yjs_command(op)
}

impl Database {
    /// The document of a `yjs` field of a row, or `None` when the row has no document there.
    ///
    /// # Errors
    ///
    /// `storage`, or `server_busy` when a stop round stopped the read.
    pub fn yjs_document_of(&self, target: &DocTarget) -> Result<Option<DocumentId>, StoreError> {
        let found = self
            .with_reader(|conn| {
                Ok(conn.prepare_cached("SELECT id FROM _yjs_documents WHERE collection = ?1 AND record = ?2 AND field = ?3").and_then(
                    |mut statement| {
                        statement
                            .query_row(rusqlite::params![target.collection.to_string(), target.record.as_str(), target.field], |row| {
                                row.get::<_, String>(0)
                            })
                            .optional()
                    },
                ))
            })
            .map_err(read_failure)?;
        Ok(found.map_err(storage)?.map(DocumentId::from))
    }

    /// The row field that holds `document`: one read of its `_yjs_documents` row, with no checkpoint and no log. The
    /// target of a document id does not change, so a later [`Database::yjs_load`] gives the same target.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `storage`; `server_busy` when a stop round stopped the read.
    pub fn yjs_target(&self, document: &DocumentId) -> Result<DocTarget, StoreError> {
        self.with_reader(|conn| Ok(known(conn, document).and_then(|row| target_of(row.target)))).map_err(read_failure)?
    }

    /// True when the share row `id` of `collection` exists, read with full authority (spec 14.5): a share connection holds
    /// while its row exists. A collection that the schema does not have holds no share row.
    ///
    /// # Errors
    ///
    /// `storage`; `server_busy` when a stop round stopped the read.
    pub fn yjs_share_exists(&self, collection: &CollectionName, id: &RowId) -> Result<bool, StoreError> {
        let schema = self.schema();
        let Some(spec) = schema.collections.get(collection) else { return Ok(false) };
        let found = self.with_reader(|conn| Ok(read_row(conn, collection, spec, id))).map_err(read_failure)?;
        Ok(found.map_err(storage)?.is_some())
    }

    /// The document sequence of `document` (the number of its last batch): one read of its `_yjs_documents` row. A room
    /// reads it before a server append, to see a commit of a row transaction that its store notice has not brought yet.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `storage`; `server_busy` when a stop round stopped the read.
    pub fn yjs_seq(&self, document: &DocumentId) -> Result<u64, StoreError> {
        self.with_reader(|conn| Ok(known(conn, document).map(|row| row.seq))).map_err(read_failure)?
    }

    /// True when a job of `package` with the name `name` and the key `key` waits or runs.
    ///
    /// # Errors
    ///
    /// `storage`; `server_busy` when a stop round stopped the read.
    pub fn job_is_active(&self, package: &str, name: &str, key: &str) -> Result<bool, StoreError> {
        self.with_reader(|conn| {
            Ok(crate::jobs::active_on(conn, package, name, Some(key))
                .map(|id| id.is_some())
                .map_err(|error| StoreError::Storage(error.message)))
        })
        .map_err(read_failure)?
    }

    /// A document in one read transaction: its row, its checkpoint and the log after the checkpoint.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `storage`; `server_busy` when a stop round stopped the read.
    pub fn yjs_load(&self, document: &DocumentId) -> Result<Loaded, StoreError> {
        // `with_reader` runs this in one read transaction.
        self.with_reader(|conn| Ok(load_on(conn, document))).map_err(read_failure)?
    }

    /// Appends the batches in order in one writer transaction (ruling 13): each batch is checked (its document, the right
    /// of its source, `expect_seq`) and appended, or left out with its refusal. The transaction takes no commit sequence
    /// and calls no `on_commit`.
    ///
    /// # Errors
    ///
    /// `storage` (nothing is appended), `read_only`, `server_busy` when the writer has stopped.
    pub fn yjs_append(&self, batches: Vec<AppendBatch>) -> Result<Vec<Appended>, StoreError> {
        match written(self, YjsOp::Append(batches))? {
            YjsAnswer::Appended(appended) => Ok(appended),
            YjsAnswer::Done | YjsAnswer::Refused(_) | YjsAnswer::Deleted(_) | YjsAnswer::Compacted(_) => {
                Err(StoreError::Storage("the writer gave another answer to an append".into()))
            }
        }
    }

    /// The compaction of a document in one transaction: the checkpoint at `seq` with `state`, the updates up to `seq`
    /// pruned, and the counters set from the updates that stay.
    ///
    /// A `seq` below the checkpoint of the document writes nothing (`written` false): the checkpoint never moves back.
    /// The answer holds the log counters after the transaction.
    ///
    /// # Errors
    ///
    /// `unknown_document`, `storage`, `read_only`, `server_busy`.
    pub fn yjs_compact(&self, document: &DocumentId, seq: u64, state: Vec<u8>) -> Result<Compacted, StoreError> {
        match written(self, YjsOp::Compact { document: document.clone(), seq, state })? {
            YjsAnswer::Compacted(compacted) => Ok(compacted),
            YjsAnswer::Done | YjsAnswer::Refused(_) | YjsAnswer::Appended(_) | YjsAnswer::Deleted(_) => {
                Err(StoreError::Storage("the writer gave another answer to a compaction".into()))
            }
        }
    }

    /// The state of a document at `seq`: the checkpoint and the log up to `seq` when the checkpoint is at or below it, or
    /// the state of a version with that sequence.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `not_retained` when no checkpoint, log or version holds `seq`; `storage`; `server_busy`.
    pub fn yjs_state_at(&self, document: &DocumentId, seq: u64) -> Result<super::StateAt, StoreError> {
        self.with_reader(|conn| {
            Ok((|| {
                // `with_reader` runs this in one read transaction.
                let tx = conn;
                let row = known(tx, document)?;
                if seq <= row.seq && seq >= row.checkpoint_seq {
                    let checkpoint = checkpoint_of(tx, document.as_str())?;
                    let held = match &checkpoint {
                        Some((at, _)) => *at == row.checkpoint_seq,
                        None => row.checkpoint_seq == 0,
                    };
                    if held {
                        let log = log_of(tx, document.as_str(), row.checkpoint_seq, seq)?;
                        return Ok((checkpoint.map(|(_, state)| state), log.into_iter().map(|(_, data)| data).collect()));
                    }
                }
                let version = tx
                    .prepare_cached("SELECT state FROM _yjs_versions WHERE document = ?1 AND seq = ?2 ORDER BY created_at DESC, id LIMIT 1")
                    .and_then(|mut statement| {
                        statement.query_row(rusqlite::params![document.as_str(), stored(seq)?], |row| row.get::<_, Vec<u8>>(0)).optional()
                    })
                    .map_err(storage)?;
                version.map(|state| (Some(state), Vec::new())).ok_or(StoreError::NotRetained(seq))
            })())
        })
        .map_err(read_failure)?
    }

    /// Stores a version of a document with its full state.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `conflict` for a used version id; `storage`, `read_only`, `server_busy`.
    pub fn yjs_create_version(&self, document: &DocumentId, row: VersionRow, state: Vec<u8>) -> Result<(), StoreError> {
        written(self, YjsOp::CreateVersion { document: document.clone(), row, state, user: None }).map(|_| ())
    }

    /// [`Database::yjs_create_version`] for a user: the update rule of the row is checked in the transaction of the
    /// write. The inner error is the refusal.
    ///
    /// # Errors
    ///
    /// As [`Database::yjs_create_version`].
    pub fn yjs_create_version_for(
        &self,
        user: &User,
        document: &DocumentId,
        row: VersionRow,
        state: Vec<u8>,
    ) -> Result<Result<(), AppendRefusal>, StoreError> {
        match written(self, YjsOp::CreateVersion { document: document.clone(), row, state, user: Some(user.clone()) })? {
            YjsAnswer::Done => Ok(Ok(())),
            YjsAnswer::Refused(refusal) => Ok(Err(refusal)),
            // No other answer comes for a version write.
            YjsAnswer::Appended(_) | YjsAnswer::Deleted(_) | YjsAnswer::Compacted(_) => {
                Err(StoreError::Storage("the writer gave another answer to a version".into()))
            }
        }
    }

    /// The versions of a document, oldest first, with no state.
    ///
    /// # Errors
    ///
    /// `unknown_document`, `storage`, `server_busy`.
    pub fn yjs_versions(&self, document: &DocumentId) -> Result<Vec<VersionRow>, StoreError> {
        self.with_reader(|conn| {
            Ok((|| {
                // `with_reader` runs this in one read transaction.
                let tx = conn;
                known(tx, document)?;
                let mut statement = tx
                    .prepare_cached(
                        "SELECT id, seq, kind, label, created_by, created_at FROM _yjs_versions WHERE document = ?1 ORDER BY created_at, id",
                    )
                    .map_err(storage)?;
                let rows = statement
                    .query_map([document.as_str()], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, i64>(5)?,
                        ))
                    })
                    .map_err(storage)?;
                rows.map(|row| {
                    let (id, seq, kind, label, created_by, created_at) = row.map_err(storage)?;
                    let kind = VersionKind::parse(&kind).ok_or_else(|| StoreError::Storage(format!("the version kind {kind} is unknown")))?;
                    Ok(VersionRow { id, seq: unsigned(seq)?, kind, label, created_by: created_by.map(UserId::from), created_at })
                })
                .collect()
            })())
        })
        .map_err(read_failure)?
    }

    /// The sequence and the state of a version of a document.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `not_found` for no version with the id; `storage`, `server_busy`.
    pub fn yjs_version_state(&self, document: &DocumentId, id: &str) -> Result<(u64, Vec<u8>), StoreError> {
        // `with_reader` runs this in one read transaction.
        self.with_reader(|conn| Ok(version_state_on(conn, document, id))).map_err(read_failure)?
    }

    /// Deletes a version of a document; false when it had none with the id.
    ///
    /// # Errors
    ///
    /// `unknown_document`, `storage`, `read_only`, `server_busy`.
    pub fn yjs_delete_version(&self, document: &DocumentId, id: &str) -> Result<bool, StoreError> {
        match written(self, YjsOp::DeleteVersion { document: document.clone(), id: id.to_string(), user: None })? {
            YjsAnswer::Deleted(deleted) => Ok(deleted),
            YjsAnswer::Done | YjsAnswer::Refused(_) | YjsAnswer::Appended(_) | YjsAnswer::Compacted(_) => {
                Err(StoreError::Storage("the writer gave another answer to a delete".into()))
            }
        }
    }

    /// [`Database::yjs_delete_version`] for a user: the update rule of the row is checked in the transaction of the
    /// delete. The inner error is the refusal.
    ///
    /// # Errors
    ///
    /// As [`Database::yjs_delete_version`].
    pub fn yjs_delete_version_for(&self, user: &User, document: &DocumentId, id: &str) -> Result<Result<bool, AppendRefusal>, StoreError> {
        match written(self, YjsOp::DeleteVersion { document: document.clone(), id: id.to_string(), user: Some(user.clone()) })? {
            YjsAnswer::Deleted(deleted) => Ok(Ok(deleted)),
            YjsAnswer::Refused(refusal) => Ok(Err(refusal)),
            YjsAnswer::Done | YjsAnswer::Appended(_) | YjsAnswer::Compacted(_) => {
                Err(StoreError::Storage("the writer gave another answer to a delete".into()))
            }
        }
    }

    /// Moves the notify mark of a document to `seq` when it is below it (the after-append trigger ran up to `seq`).
    ///
    /// # Errors
    ///
    /// `unknown_document`, `storage`, `read_only`, `server_busy`.
    pub fn yjs_mark_notified(&self, document: &DocumentId, seq: u64) -> Result<(), StoreError> {
        written(self, YjsOp::MarkNotified { document: document.clone(), seq }).map(|_| ())
    }

    /// Sets the sequence that the derived text of a document holds.
    ///
    /// # Errors
    ///
    /// `unknown_document`, `storage`, `read_only`, `server_busy`.
    pub fn yjs_mark_text(&self, document: &DocumentId, seq: u64) -> Result<(), StoreError> {
        written(self, YjsOp::MarkText { document: document.clone(), seq }).map(|_| ())
    }

    /// The target, the sequence and the text mark of a document: one read of its `_yjs_documents` row.
    ///
    /// # Errors
    ///
    /// `unknown_document`; `storage`; `server_busy` when a stop round stopped the read.
    pub fn yjs_text_state(&self, document: &DocumentId) -> Result<TextState, StoreError> {
        self.with_reader(|conn| {
            Ok(known(conn, document).and_then(|row| {
                let target = target_of(row.target)?;
                Ok(TextState { target, seq: row.seq, text_seq: row.text_seq, notified_seq: row.notified_seq })
            }))
        })
        .map_err(read_failure)?
    }

    /// The documents of these fields whose sequence is above their text mark.
    ///
    /// # Errors
    ///
    /// `storage`, `server_busy`.
    pub fn yjs_stale_texts(&self, fields: &[(CollectionName, String)]) -> Result<Vec<DocumentId>, StoreError> {
        self.with_reader(|conn| {
            Ok((|| {
                let mut found = Vec::new();
                let mut statement = conn
                    .prepare_cached("SELECT id FROM _yjs_documents WHERE collection = ?1 AND field = ?2 AND seq > text_seq ORDER BY id")
                    .map_err(storage)?;
                for (collection, field) in fields {
                    let rows = statement
                        .query_map(rusqlite::params![collection.to_string(), field], |row| row.get::<_, String>(0))
                        .map_err(storage)?;
                    for row in rows {
                        found.push(DocumentId::from(row.map_err(storage)?));
                    }
                }
                Ok(found)
            })())
        })
        .map_err(read_failure)?
    }

    /// The documents of these fields whose sequence is above their notify mark: (document, target, seq, notified_seq).
    ///
    /// # Errors
    ///
    /// `storage`, `server_busy`.
    pub fn yjs_pending_triggers(&self, fields: &[(CollectionName, String)]) -> Result<Vec<(DocumentId, DocTarget, u64, u64)>, StoreError> {
        self.with_reader(|conn| {
            Ok((|| {
                let mut found = Vec::new();
                let mut statement = conn
                    .prepare_cached(
                        "SELECT id, record, seq, notified_seq FROM _yjs_documents
                         WHERE collection = ?1 AND field = ?2 AND seq > notified_seq ORDER BY id",
                    )
                    .map_err(storage)?;
                for (collection, field) in fields {
                    let rows = statement
                        .query_map(rusqlite::params![collection.to_string(), field], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?))
                        })
                        .map_err(storage)?;
                    for row in rows {
                        let (id, record, seq, notified) = row.map_err(storage)?;
                        let target = DocTarget { collection: collection.clone(), record: RowId::from(record), field: field.clone() };
                        found.push((DocumentId::from(id), target, unsigned(seq)?, unsigned(notified)?));
                    }
                }
                Ok(found)
            })())
        })
        .map_err(read_failure)?
    }

    /// Arms the fault of `Options::yjs_append_fault` (test-support): the count of `yjs_append` transactions starts at 0.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_yjs_append_fault(&self) {
        self.yjs_fault_count().mark();
    }
}
