//! The SQLite database: one writer thread, a few reader connections, a migration ledger.
use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender},
    },
    thread::JoinHandle,
};

use rusqlite::{Connection, TransactionBehavior, types::ValueRef};

use crate::{
    capture::{Capture, load_columns, table_names, to_changes},
    expr::{Expr, ExprError},
    names::{CollectionName, RowId},
    scalar::{Row, Scalar, User, Value},
    schema::{Collection, FieldType, Schema, SchemaError},
};

const READERS: usize = 4;

/// One row change of a commit, with the row before and after it. Both rows have the schema's fields and `_version`.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// The collection of the row.
    pub collection: CollectionName,
    /// The row before the change; `None` for an insert.
    pub old: Option<Row>,
    /// The row after the change; `None` for a delete.
    pub new: Option<Row>,
}

/// The changes of one write batch, sent to `Options::on_commit` after the transaction commits.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    /// The sequence number of the commit. Each commit has the next number.
    pub seq: u64,
    /// The row changes, in the order SQLite made them.
    pub changes: Vec<Change>,
}

/// Why a hook refused a row.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum HookError {
    /// The hook refused the row; the text goes to the client as the message of `hook_rejected`.
    Rejected(String),
    /// The hook ran past its time limit.
    Timeout,
}

/// Server code that can change or refuse a row before it is stored. It runs on the writer thread, inside the write's transaction.
pub trait Hooks {
    /// Gets the row of an insert after the `create` rule passed, and returns the row to store.
    ///
    /// # Errors
    ///
    /// A `HookError` refuses the insert; the whole batch then fails.
    fn before_create(&mut self, collection: &CollectionName, row: Row) -> Result<Row, HookError>;

    /// Gets the merged row of an update and the stored row, and returns the row to store. The `id` must not change.
    ///
    /// # Errors
    ///
    /// A `HookError` refuses the update; the whole batch then fails.
    fn before_update(&mut self, collection: &CollectionName, new: Row, old: &Row) -> Result<Row, HookError>;
}

/// Hooks that store every row as it is.
pub struct NoHooks;

impl Hooks for NoHooks {
    fn before_create(&mut self, _collection: &CollectionName, row: Row) -> Result<Row, HookError> {
        Ok(row)
    }

    fn before_update(&mut self, _collection: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
        Ok(new)
    }
}

/// Runs on the writer thread, because a QuickJS runtime cannot move between threads.
pub type HooksFactory = Box<dyn FnOnce() -> Box<dyn Hooks> + Send>;

/// What `Database::open` runs on the writer thread.
pub struct Options {
    /// Makes the hooks, on the writer thread.
    pub hooks: HooksFactory,
    /// Gets each commit on the writer thread, before `Database::write` returns. It must not block:
    /// every write waits for it. A panic in it is logged and does not fail the write.
    pub on_commit: Box<dyn Fn(Arc<Commit>) + Send>,
}

impl Default for Options {
    fn default() -> Self {
        Options { hooks: Box::new(|| Box::new(NoHooks)), on_commit: Box::new(|_| {}) }
    }
}

/// The result of a query.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The rows that the user may read and that match the filter, ordered by `id`.
    pub rows: Vec<Row>,
    /// The sequence number of the last commit that the rows include.
    pub seq: u64,
}

/// Why a query failed.
///
/// It derives `Clone` and `PartialEq` because it crosses a channel and tests compare it, so a
/// storage cause is kept as text, not as a source error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum QueryError {
    /// The schema has no collection of this name.
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(CollectionName),
    /// The filter does not pass `Expr::check` for the collection.
    #[error("invalid filter: {0}")]
    InvalidExpression(ExprError),
    /// SQLite failed; the text holds the cause.
    #[error("storage error: {0}")]
    Storage(String),
}

impl QueryError {
    /// The error code that a client sees.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            QueryError::UnknownCollection(_) => "unknown_collection",
            QueryError::InvalidExpression(_) => "invalid_expression",
            QueryError::Storage(_) => "storage",
        }
    }
}

fn storage(error: impl std::fmt::Display) -> QueryError {
    QueryError::Storage(error.to_string())
}

/// One change a client asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Adds a row. It must have every field of the collection.
    Insert {
        /// The collection.
        collection: CollectionName,
        /// The whole row, with its `id`.
        row: Row,
    },
    /// Changes some fields of a row. The `id` cannot change.
    Update {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
        /// The fields to change and their new values.
        set: Row,
    },
    /// Removes a row.
    Delete {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
    },
}

/// Why a write failed. `code` gives the error code that a client sees.
///
/// It derives `Clone` and `PartialEq` because it crosses the writer thread's channel and tests
/// compare it, so a storage cause is kept as text, not as a source error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum WriteError {
    /// The schema has no collection of this name.
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(CollectionName),
    /// The collection's rule for this kind of write is missing or false for the row.
    #[error("the {op} rule of collection \"{collection}\" denies this write")]
    RuleDenied {
        /// The collection.
        collection: CollectionName,
        /// The rule: `create`, `update` or `delete`.
        op: &'static str,
    },
    /// A field is unknown, missing or of the wrong type, or a constraint of the table failed.
    #[error("collection \"{collection}\": {message}")]
    InvalidRow {
        /// The collection.
        collection: CollectionName,
        /// What is wrong with the row.
        message: String,
    },
    /// A hook refused the row, or panicked.
    #[error("{0}")]
    HookRejected(String),
    /// A hook ran past its time limit.
    #[error("a hook took too long")]
    HookTimeout,
    /// No row has this `id`.
    #[error("collection \"{collection}\": no row with id \"{id}\"")]
    NotFound {
        /// The collection.
        collection: CollectionName,
        /// The `id` that was not found.
        id: RowId,
    },
    /// A row with this `id` exists already.
    #[error("collection \"{collection}\": a row with id \"{id}\" exists already")]
    Conflict {
        /// The collection.
        collection: CollectionName,
        /// The `id` that is taken.
        id: RowId,
    },
    /// SQLite failed, or the writer thread stopped; the text holds the cause.
    #[error("storage error: {0}")]
    Storage(String),
}

impl WriteError {
    /// The error code that a client sees.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            WriteError::UnknownCollection(_) => "unknown_collection",
            WriteError::RuleDenied { .. } => "rule_denied",
            WriteError::InvalidRow { .. } => "invalid_row",
            WriteError::HookRejected(_) => "hook_rejected",
            WriteError::HookTimeout => "hook_timeout",
            WriteError::NotFound { .. } => "not_found",
            WriteError::Conflict { .. } => "conflict",
            WriteError::Storage(_) => "storage",
        }
    }
}

/// Why `Database::open` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OpenError {
    /// The schema did not pass `Schema::validate`.
    #[error(transparent)]
    Schema(#[from] SchemaError),
    /// The data directory cannot be made.
    #[error("cannot create the data directory {}", path.display())]
    CreateDir {
        /// The data directory.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The database file cannot be opened.
    #[error("cannot open {}", path.display())]
    Open {
        /// The database file.
        path: PathBuf,
        /// The cause.
        source: rusqlite::Error,
    },
    /// The pragmas or the bookkeeping tables cannot be set up.
    #[error("cannot set up {}", path.display())]
    Setup {
        /// The database file.
        path: PathBuf,
        /// The cause.
        source: rusqlite::Error,
    },
    /// A reader connection cannot be opened.
    #[error("cannot open a reader on {}", path.display())]
    Reader {
        /// The database file.
        path: PathBuf,
        /// The cause.
        source: rusqlite::Error,
    },
    /// The columns of the existing tables cannot be read.
    #[error("cannot read the table columns")]
    Columns(#[source] rusqlite::Error),
    /// The OS refused a new thread.
    #[error("cannot start the writer thread")]
    Spawn(#[source] std::io::Error),
    /// The writer thread ended before it reported that it was ready.
    #[error("the writer thread stopped before it was ready")]
    WriterStopped,
}

/// Why `Database::migrate` failed. A failed migration file rolls back and stops the run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MigrateError {
    /// The migrations directory cannot be listed.
    #[error("cannot read the migrations directory {}", dir.display())]
    ReadDir {
        /// The migrations directory.
        dir: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A `.sql` file has a name that is not UTF-8, so the ledger cannot record it.
    #[error("the migration file name {} is not valid UTF-8", path.display())]
    FileName {
        /// The file.
        path: PathBuf,
    },
    /// The `_migrations` ledger cannot be read.
    #[error("cannot read the migration ledger for {name}")]
    Ledger {
        /// The file name of the migration.
        name: String,
        /// The cause.
        source: rusqlite::Error,
    },
    /// A migration file cannot be read.
    #[error("cannot read the migration {name}")]
    ReadFile {
        /// The file name of the migration.
        name: String,
        /// The cause.
        source: std::io::Error,
    },
    /// The SQL of the file failed.
    #[error("migration {name} of package \"{package}\" failed")]
    Sql {
        /// The package of the migration.
        package: String,
        /// The file name of the migration.
        name: String,
        /// The SQLite error.
        source: rusqlite::Error,
    },
    /// Starting, recording or committing the migration's transaction failed.
    #[error("migration {name}: cannot {step}")]
    Transaction {
        /// The file name of the migration.
        name: String,
        /// The step that failed.
        step: &'static str,
        /// The cause.
        source: rusqlite::Error,
    },
    /// The columns cannot be read after the migrations, so change events could not be mapped.
    #[error("cannot read the table columns after the migration")]
    Columns(#[source] rusqlite::Error),
    /// The writer thread has stopped.
    #[error("the writer thread has stopped")]
    WriterStopped,
}

/// One way in which the tables differ from the schema.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TableProblem {
    /// The collection has no table.
    #[error("collection \"{collection}\" has no table; a migration must create it")]
    NoTable {
        /// The collection.
        collection: CollectionName,
    },
    /// The table lacks a column for a field, or `_version`.
    #[error("collection \"{collection}\": the table has no column \"{column}\"; a migration must add it")]
    NoColumn {
        /// The collection.
        collection: CollectionName,
        /// The missing column.
        column: String,
    },
}

/// Why `Database::check_tables` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TableCheckError {
    /// The table definitions cannot be read.
    #[error("cannot read the tables")]
    Read(#[source] QueryError),
    /// Each way in which the tables differ from the schema.
    #[error("the tables do not match the schema: {}", join_problems(.0))]
    Mismatch(Vec<TableProblem>),
}

fn join_problems(problems: &[TableProblem]) -> String {
    problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

/// A stored value that does not fit its field.
#[derive(Debug, thiserror::Error)]
enum ValueError {
    #[error("a stored text value is not valid UTF-8")]
    Utf8(#[source] std::string::FromUtf8Error),
    #[error("a stored {stored:?} value does not fit the field type {expected}")]
    Mismatch { stored: rusqlite::types::Type, expected: &'static str },
    #[error("a stored value of a json field is not valid JSON")]
    Json(#[source] serde_json::Error),
}

/// The error and each of its sources, joined with ": ", for an error that keeps its cause as text.
fn chain_text(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn write_storage(error: impl std::fmt::Display) -> WriteError {
    WriteError::Storage(error.to_string())
}

fn hook_error(error: HookError) -> WriteError {
    match error {
        HookError::Rejected(message) => WriteError::HookRejected(message),
        HookError::Timeout => WriteError::HookTimeout,
    }
}

fn unknown<'a>(schema: &'a Schema, collection: &CollectionName) -> Result<&'a Collection, WriteError> {
    schema.collections.get(collection).ok_or_else(|| WriteError::UnknownCollection(collection.clone()))
}

/// A hook is full-trust code, but a panic in it must fail only its batch.
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

fn run_hook(call: impl FnOnce() -> Result<Row, HookError>) -> Result<Row, WriteError> {
    match std::panic::catch_unwind(AssertUnwindSafe(call)) {
        Ok(result) => result.map_err(hook_error),
        Err(payload) => {
            let message = panic_message(payload);
            tracing::error!(panic = %message, "a hook panicked; its batch fails");
            Err(WriteError::HookRejected(format!("the hook panicked: {message}")))
        }
    }
}

fn allow(collection: &CollectionName, op: &'static str, rule: Option<&Expr>, row: &Row, user: &User) -> Result<(), WriteError> {
    match rule {
        Some(rule) if rule.eval(row, user) => Ok(()),
        _ => Err(WriteError::RuleDenied { collection: collection.clone(), op }),
    }
}

fn type_name(field_type: &FieldType) -> &'static str {
    match field_type {
        FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. } => "text",
        FieldType::Int | FieldType::Date => "an integer",
        FieldType::Real => "a number",
        FieldType::Bool => "a boolean",
        FieldType::Json => "a JSON value",
    }
}

fn fits(field_type: &FieldType, value: &Value) -> bool {
    matches!(
        (field_type, value),
        (_, Value::Null)
            | (FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. }, Value::Text(_))
            | (FieldType::Int | FieldType::Date, Value::Int(_))
            | (FieldType::Real, Value::Real(_) | Value::Int(_))
            | (FieldType::Bool, Value::Bool(_))
            | (FieldType::Json, Value::Json(_))
    )
}

/// Each key must be a field with a value of the field's type. With `complete`, every field must be present.
fn check_types(name: &CollectionName, spec: &Collection, row: &Row, complete: bool) -> Result<(), WriteError> {
    let invalid = |message: String| WriteError::InvalidRow { collection: name.clone(), message };
    for (field, value) in row {
        let Some(spec_field) = spec.fields.get(field) else {
            return Err(invalid(format!("field \"{field}\" does not exist")));
        };
        if !fits(&spec_field.field_type, value) {
            return Err(invalid(format!("field \"{field}\" must be {}", type_name(&spec_field.field_type))));
        }
    }
    if matches!(row.get("id"), Some(Value::Null)) {
        return Err(invalid("field \"id\" must not be null".into()));
    }
    if complete && let Some(field) = spec.fields.keys().find(|field| !row.contains_key(*field)) {
        return Err(invalid(format!("field \"{field}\" is missing")));
    }
    Ok(())
}

/// JSON and JavaScript do not keep 2.0 apart from 2, so an integer for a real field becomes a real.
#[expect(
    clippy::cast_precision_loss,
    reason = "a real field holds an f64 like SQLite's REAL; an integer beyond 2^53 rounds, as SQLite rounds it"
)]
fn normalize(spec: &Collection, row: &mut Row) {
    for (field, value) in row.iter_mut() {
        if let (Some(FieldType::Real), Value::Int(int)) = (spec.fields.get(field).map(|f| &f.field_type), &*value) {
            *value = Value::Real(*int as f64);
        }
    }
}

fn read_row(conn: &Connection, name: &CollectionName, spec: &Collection, id: &RowId) -> Result<Option<Row>, WriteError> {
    let rows = select_rows(conn, name, spec, "\"id\" = ?", &[Scalar::Text(id.to_string())]).map_err(write_storage)?;
    Ok(rows.into_iter().next())
}

fn sqlite_error(name: &CollectionName, id: &RowId, error: rusqlite::Error) -> WriteError {
    match &error {
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
                || failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            WriteError::Conflict { collection: name.clone(), id: id.clone() }
        }
        rusqlite::Error::SqliteFailure(failure, message)
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_NOTNULL
                || failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_CHECK =>
        {
            let detail = message.clone().unwrap_or_else(|| "a constraint failed".into());
            WriteError::InvalidRow { collection: name.clone(), message: format!("row \"{id}\": {detail}") }
        }
        _ => WriteError::Storage(format!("collection \"{name}\", id \"{id}\": {error}")),
    }
}

fn insert_row(conn: &Connection, name: &CollectionName, spec: &Collection, row: &Row) -> Result<(), WriteError> {
    let fields: Vec<&String> = spec.fields.keys().collect();
    let columns: Vec<String> = fields.iter().map(|f| format!("\"{f}\"")).collect();
    let marks = vec!["?"; fields.len()].join(", ");
    let text = format!("INSERT INTO \"{}\" ({}) VALUES ({marks})", name.table(), columns.join(", "));
    let id = id_text(row);
    conn.execute(&text, rusqlite::params_from_iter(fields.iter().map(|f| &row[*f]))).map_err(|e| sqlite_error(name, &id, e))?;
    Ok(())
}

/// The row's `id`; empty when it has none, which `check_types` refuses before a write.
fn id_text(row: &Row) -> RowId {
    match row.get("id") {
        Some(Value::Text(id)) => RowId::from(id.as_str()),
        _ => RowId::default(),
    }
}

fn update_row(conn: &Connection, name: &CollectionName, spec: &Collection, id: &RowId, new: &Row) -> Result<(), WriteError> {
    let fields: Vec<&String> = spec.fields.keys().filter(|f| *f != "id").collect();
    let mut assignments: Vec<String> = fields.iter().map(|f| format!("\"{f}\" = ?")).collect();
    assignments.push("\"_version\" = \"_version\" + 1".into());
    let text = format!("UPDATE \"{}\" SET {} WHERE \"id\" = ?", name.table(), assignments.join(", "));
    let id_value = Value::Text(id.to_string());
    let params = fields.iter().map(|f| &new[*f]).chain(std::iter::once(&id_value));
    let changed = conn.execute(&text, rusqlite::params_from_iter(params)).map_err(|e| sqlite_error(name, id, e))?;
    expect_one(changed, name, id)
}

fn delete_row(conn: &Connection, name: &CollectionName, id: &RowId) -> Result<(), WriteError> {
    let text = format!("DELETE FROM \"{}\" WHERE \"id\" = ?", name.table());
    let changed = conn.execute(&text, [id.as_str()]).map_err(|e| sqlite_error(name, id, e))?;
    expect_one(changed, name, id)
}

fn expect_one(changed: usize, name: &CollectionName, id: &RowId) -> Result<(), WriteError> {
    if changed == 1 { Ok(()) } else { Err(WriteError::NotFound { collection: name.clone(), id: id.clone() }) }
}

fn apply(conn: &Connection, schema: &Schema, hooks: &mut dyn Hooks, user: &User, op: Op) -> Result<(), WriteError> {
    match op {
        Op::Insert { collection, mut row } => {
            let spec = unknown(schema, &collection)?;
            normalize(spec, &mut row);
            allow(&collection, "create", spec.rules.create.as_ref(), &row, user)?;
            check_types(&collection, spec, &row, true)?;
            let mut row = run_hook(|| hooks.before_create(&collection, row))?;
            normalize(spec, &mut row);
            check_types(&collection, spec, &row, true)?;
            insert_row(conn, &collection, spec, &row)
        }
        Op::Update { collection, id, mut set } => {
            let spec = unknown(schema, &collection)?;
            let old = read_row(conn, &collection, spec, &id)?
                .ok_or_else(|| WriteError::NotFound { collection: collection.clone(), id: id.clone() })?;
            allow(&collection, "update", spec.rules.update.as_ref(), &old, user)?;
            if set.contains_key("id") {
                return Err(WriteError::InvalidRow { collection, message: "field \"id\" cannot be changed".into() });
            }
            normalize(spec, &mut set);
            check_types(&collection, spec, &set, false)?;
            let mut new = old.clone();
            new.remove("_version");
            new.extend(set);
            // Checked on the merged row too: otherwise a user could give a row away.
            allow(&collection, "update", spec.rules.update.as_ref(), &new, user)?;
            let mut new = run_hook(|| hooks.before_update(&collection, new, &old))?;
            normalize(spec, &mut new);
            check_types(&collection, spec, &new, true)?;
            if id_text(&new) != id {
                return Err(WriteError::InvalidRow { collection, message: "field \"id\" cannot be changed".into() });
            }
            update_row(conn, &collection, spec, &id, &new)
        }
        Op::Delete { collection, id } => {
            let spec = unknown(schema, &collection)?;
            let old = read_row(conn, &collection, spec, &id)?
                .ok_or_else(|| WriteError::NotFound { collection: collection.clone(), id: id.clone() })?;
            allow(&collection, "delete", spec.rules.delete.as_ref(), &old, user)?;
            delete_row(conn, &collection, &id)
        }
    }
}

/// Runs the whole batch in one transaction. The transaction rolls back when it is dropped without a commit.
fn write_batch(conn: &mut Connection, schema: &Schema, hooks: &mut dyn Hooks, user: &User, ops: Vec<Op>) -> Result<u64, WriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(write_storage)?;
    for op in ops {
        apply(&tx, schema, hooks, user, op)?;
    }
    let seq: i64 =
        tx.query_row("UPDATE _meta SET value = value + 1 WHERE key = 'seq' RETURNING value", [], |r| r.get(0)).map_err(write_storage)?;
    tx.commit().map_err(write_storage)?;
    u64::try_from(seq).map_err(|e| write_storage(format!("the sequence number {seq} is out of range: {e}")))
}

/// Each command carries the caller's span, so that the writer thread's events keep the caller's context.
enum WriterCommand {
    Write { user: User, ops: Vec<Op>, span: tracing::Span, reply: Sender<Result<u64, WriteError>> },
    Migrate { package: String, dir: PathBuf, span: tracing::Span, reply: Sender<Result<Vec<String>, MigrateError>> },
    Shutdown,
}

/// A SQLite database: one writer thread for all writes, a small pool of reader connections for queries.
///
/// Dropping it stops the writer thread after the commands that are queued.
pub struct Database {
    dir: PathBuf,
    schema: Arc<Schema>,
    writer: Sender<WriterCommand>,
    writer_thread: Option<JoinHandle<()>>,
    readers: Mutex<Vec<Connection>>,
}

fn db_path(dir: &Path) -> PathBuf {
    dir.join("data.sqlite")
}

fn open_writer_connection(dir: &Path) -> Result<Connection, OpenError> {
    std::fs::create_dir_all(dir).map_err(|source| OpenError::CreateDir { path: dir.to_path_buf(), source })?;
    let path = db_path(dir);
    let conn = Connection::open(&path).map_err(|source| OpenError::Open { path: path.clone(), source })?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS _migrations (package TEXT NOT NULL, name TEXT NOT NULL, applied_at TEXT NOT NULL, PRIMARY KEY (package, name));
         CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         INSERT OR IGNORE INTO _meta (key, value) VALUES ('seq', 0);",
    )
    .map_err(|source| OpenError::Setup { path, source })?;
    Ok(conn)
}

fn open_reader(dir: &Path) -> Result<Connection, OpenError> {
    let path = db_path(dir);
    let conn = Connection::open(&path).map_err(|source| OpenError::Reader { path: path.clone(), source })?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON;").map_err(|source| OpenError::Reader { path, source })?;
    Ok(conn)
}

fn run_migrations(conn: &mut Connection, package: &str, dir: &Path) -> Result<Vec<String>, MigrateError> {
    let mut names = Vec::new();
    let read_dir = |source| MigrateError::ReadDir { dir: dir.to_path_buf(), source };
    let entries = std::fs::read_dir(dir).map_err(read_dir)?;
    for entry in entries {
        let path = entry.map_err(read_dir)?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("sql") {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| MigrateError::FileName { path: path.clone() })?;
        names.push(name.to_string());
    }
    names.sort();

    let mut applied = Vec::new();
    for name in names {
        let done: bool = conn
            .query_row("SELECT EXISTS (SELECT 1 FROM _migrations WHERE package = ?1 AND name = ?2)", [package, &name], |r| r.get(0))
            .map_err(|source| MigrateError::Ledger { name: name.clone(), source })?;
        if done {
            continue;
        }
        let _span = tracing::info_span!("migration", package, file = %name).entered();
        let sql = std::fs::read_to_string(dir.join(&name)).map_err(|source| MigrateError::ReadFile { name: name.clone(), source })?;
        let step = |step: &'static str| {
            let name = name.clone();
            move |source| MigrateError::Transaction { name, step, source }
        };
        let tx = conn.transaction().map_err(step("start a transaction"))?;
        tx.execute_batch(&sql).map_err(|source| MigrateError::Sql { package: package.to_string(), name: name.clone(), source })?;
        tx.execute("INSERT INTO _migrations (package, name, applied_at) VALUES (?1, ?2, datetime('now'))", [package, &name])
            .map_err(step("write the ledger row"))?;
        tx.commit().map_err(step("commit"))?;
        applied.push(name);
    }
    Ok(applied)
}

fn writer_loop(
    mut conn: Connection,
    schema: Arc<Schema>,
    mut columns: BTreeMap<CollectionName, Vec<String>>,
    commands: mpsc::Receiver<WriterCommand>,
    options: Options,
) {
    let Options { hooks, on_commit } = options;
    // The factory must run here, on this thread.
    let mut hooks = hooks();
    let capture = Capture::default();
    capture.install(&conn);
    let tables = table_names(&schema);
    while let Ok(command) = commands.recv() {
        match command {
            WriterCommand::Write { ops, reply, .. } if ops.is_empty() => {
                let _ = reply.send(read_seq(&conn).map_err(write_storage));
            }
            WriterCommand::Write { user, ops, span, reply } => {
                let _entered = span.enter();
                // A change from before this batch must never reach this batch's commit.
                capture.clear();
                let result = write_batch(&mut conn, &schema, hooks.as_mut(), &user, ops);
                let answer = match result {
                    Ok(seq) => {
                        let raw = capture.take();
                        let commit = Arc::new(Commit { seq, changes: to_changes(raw, &schema, &tables, &columns) });
                        // The commit is durable: a failing listener must not turn it into an error.
                        if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| on_commit(commit))) {
                            tracing::error!(seq, panic = %panic_message(payload), "the on_commit callback panicked");
                        }
                        Ok(seq)
                    }
                    Err(error) => {
                        capture.clear();
                        Err(error)
                    }
                };
                let _ = reply.send(answer);
            }
            WriterCommand::Migrate { package, dir, span, reply } => {
                let _entered = span.enter();
                let mut result = run_migrations(&mut conn, &package, &dir);
                // A migration makes no change events: what its SQL changed is dropped.
                capture.clear();
                match load_columns(&conn, &schema) {
                    Ok(fresh) => columns = fresh,
                    Err(error) if result.is_ok() => {
                        result = Err(MigrateError::Columns(error));
                    }
                    Err(_) => {}
                }
                let _ = reply.send(result);
            }
            WriterCommand::Shutdown => break,
        }
    }
}

fn read_value(value: ValueRef<'_>, field_type: &FieldType) -> Result<Value, ValueError> {
    let text = |t: &[u8]| String::from_utf8(t.to_vec()).map_err(ValueError::Utf8);
    Ok(match (value, field_type) {
        (ValueRef::Null, _) => Value::Null,
        (ValueRef::Integer(i), FieldType::Int | FieldType::Date) => Value::Int(i),
        (ValueRef::Integer(i), FieldType::Bool) => Value::Bool(i != 0),
        #[expect(
            clippy::cast_precision_loss,
            reason = "a real field holds an f64 like SQLite's REAL; an integer beyond 2^53 rounds, as SQLite rounds it"
        )]
        (ValueRef::Integer(i), FieldType::Real) => Value::Real(i as f64),
        (ValueRef::Real(r), FieldType::Real) => Value::Real(r),
        (ValueRef::Text(t), FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. }) => Value::Text(text(t)?),
        (ValueRef::Text(t), FieldType::Json) => Value::Json(serde_json::from_str(&text(t)?).map_err(ValueError::Json)?),
        (other, expected) => return Err(ValueError::Mismatch { stored: other.data_type(), expected: expected.name() }),
    })
}

fn select_rows(
    conn: &Connection,
    name: &CollectionName,
    collection: &Collection,
    sql: &str,
    params: &[Scalar],
) -> Result<Vec<Row>, QueryError> {
    let columns: Vec<String> = collection.fields.keys().map(|f| format!("\"{f}\"")).collect();
    let text = format!("SELECT {}, \"_version\" FROM \"{}\" WHERE {sql} ORDER BY \"id\"", columns.join(", "), name.table());
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
    let mut out = Vec::new();
    while let Some(raw) = rows.next().map_err(storage)? {
        let mut row = Row::new();
        for (index, (field, spec)) in collection.fields.iter().enumerate() {
            let value = read_value(raw.get_ref(index).map_err(storage)?, &spec.field_type)
                .map_err(|e| QueryError::Storage(format!("collection \"{name}\", field \"{field}\": {}", chain_text(&e))))?;
            row.insert(field.clone(), value);
        }
        let version: i64 = raw.get(collection.fields.len()).map_err(storage)?;
        row.insert("_version".into(), Value::Int(version));
        out.push(row);
    }
    Ok(out)
}

fn read_seq(conn: &Connection) -> Result<u64, QueryError> {
    let seq: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).map_err(storage)?;
    u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))
}

impl Database {
    /// Opens (or creates) the database in `dir` and starts the writer thread. The schema must be valid;
    /// the tables are not checked here: run the migrations, then `check_tables`.
    ///
    /// # Errors
    ///
    /// An invalid schema, a directory or database file that cannot be opened, or a writer thread that cannot start.
    pub fn open(dir: &Path, schema: Schema, options: Options) -> Result<Database, OpenError> {
        schema.validate()?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let (writer, commands) = mpsc::channel();
        let data_dir = dir.to_path_buf();
        let schema = Arc::new(schema);
        let writer_schema = schema.clone();
        let writer_thread = std::thread::Builder::new()
            .name("ferrobase-writer".into())
            .spawn(move || {
                let opened = open_writer_connection(&data_dir).and_then(|conn| {
                    let columns = load_columns(&conn, &writer_schema).map_err(OpenError::Columns)?;
                    Ok((conn, columns))
                });
                match opened {
                    Ok((conn, columns)) => {
                        let _ = ready_tx.send(Ok(()));
                        let run = std::panic::catch_unwind(AssertUnwindSafe(|| writer_loop(conn, writer_schema, columns, commands, options)));
                        if let Err(payload) = run {
                            // The callers see a storage error: their reply channel closes.
                            tracing::error!(panic = %panic_message(payload), "the writer thread panicked; the database takes no more writes");
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })
            .map_err(OpenError::Spawn)?;
        ready_rx.recv().map_err(|_| OpenError::WriterStopped)??;
        let readers = (0..READERS).map(|_| open_reader(dir)).collect::<Result<Vec<_>, _>>()?;
        Ok(Database { dir: dir.to_path_buf(), schema, writer, writer_thread: Some(writer_thread), readers: Mutex::new(readers) })
    }

    /// Applies the `.sql` files of `migrations_dir` that the ledger does not list for `package`, in name
    /// order, each in its own transaction. Returns the names of the files it applied. A migration makes no commit.
    ///
    /// # Errors
    ///
    /// A file that cannot be read or whose SQL fails. The files before it stay applied.
    pub fn migrate(&self, package: &str, migrations_dir: &Path) -> Result<Vec<String>, MigrateError> {
        let (reply, answer) = mpsc::channel();
        self.writer
            .send(WriterCommand::Migrate {
                package: package.to_string(),
                dir: migrations_dir.to_path_buf(),
                span: tracing::Span::current(),
                reply,
            })
            .map_err(|_| MigrateError::WriterStopped)?;
        answer.recv().map_err(|_| MigrateError::WriterStopped)?
    }

    /// Takes a reader from the pool, or opens one more when all are in use.
    fn with_reader<T>(&self, work: impl FnOnce(&Connection) -> Result<T, QueryError>) -> Result<T, QueryError> {
        let pooled = self.readers.lock().map_err(storage)?.pop();
        let conn = match pooled {
            Some(conn) => conn,
            None => open_reader(&self.dir).map_err(|e| storage(chain_text(&e)))?,
        };
        let result = (|| {
            conn.execute_batch("BEGIN DEFERRED").map_err(storage)?;
            let out = work(&conn);
            let ended = conn.execute_batch("ROLLBACK").map_err(storage);
            let out = out?;
            ended?;
            Ok(out)
        })();
        // A connection that failed to end its transaction is not safe to reuse.
        if !conn.is_autocommit() {
            return result;
        }
        self.readers.lock().map_err(storage)?.push(conn);
        result
    }

    /// The rows of `collection` that the read rule lets `user` see and that match `filter`, with the
    /// sequence number that they include. A collection without a read rule gives no rows.
    ///
    /// # Errors
    ///
    /// An unknown collection, a filter that `Expr::check` refuses, or a SQLite failure.
    pub fn query(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>) -> Result<Snapshot, QueryError> {
        let definition = self.schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.clone()))?;
        if let Some(filter) = filter {
            filter.check(&definition.field_names(), false).map_err(QueryError::InvalidExpression)?;
        }
        let (mut sql, mut params) = match &definition.rules.read {
            Some(rule) => rule.to_sql(user),
            None => ("(0)".to_string(), Vec::new()),
        };
        if let Some(filter) = filter {
            let (filter_sql, filter_params) = filter.to_sql(user);
            sql = format!("({sql}) AND ({filter_sql})");
            params.extend(filter_params);
        }
        self.with_reader(|conn| {
            let seq = read_seq(conn)?;
            let rows = select_rows(conn, collection, definition, &sql, &params)?;
            Ok(Snapshot { rows, seq })
        })
    }

    /// Applies the operations in one transaction and returns the commit's sequence number.
    /// Blocks until the writer thread answers; `on_commit` has run by then. An empty batch makes no
    /// commit and returns the current sequence number.
    ///
    /// # Errors
    ///
    /// The first operation that fails ends the batch, and nothing of it is stored. `WriteError::code`
    /// gives the code for the client.
    pub fn write(&self, user: &User, ops: Vec<Op>) -> Result<u64, WriteError> {
        let (reply, answer) = mpsc::channel();
        self.writer
            .send(WriterCommand::Write { user: user.clone(), ops, span: tracing::Span::current(), reply })
            .map_err(|_| WriteError::Storage("the writer thread has stopped".into()))?;
        answer.recv().map_err(|_| WriteError::Storage("the writer thread stopped during the write".into()))?
    }

    /// The schema that the database was opened with.
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Checks, after the migrations, that each collection of the schema has a table with a column for
    /// each declared field and a `_version` column. The migration declares them; the server reads and
    /// writes them all, so a missing one would fail later, at the first query or write.
    ///
    /// # Errors
    ///
    /// `TableCheckError::Mismatch` with every missing table and column, or a failure to read them.
    pub fn check_tables(&self) -> Result<(), TableCheckError> {
        let schema = self.schema.clone();
        let problems = self
            .with_reader(|conn| {
                let mut problems = Vec::new();
                for (name, collection) in &schema.collections {
                    // The table name comes from a validated schema name, so it is safe as a quoted identifier.
                    let mut statement = conn.prepare(&format!("PRAGMA table_info(\"{}\")", name.table())).map_err(storage)?;
                    let columns = statement
                        .query_map([], |r| r.get::<_, String>(1))
                        .map_err(storage)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(storage)?;
                    if columns.is_empty() {
                        problems.push(TableProblem::NoTable { collection: name.clone() });
                        continue;
                    }
                    for column in collection.fields.keys().map(String::as_str).chain(std::iter::once("_version")) {
                        if !columns.iter().any(|c| c == column) {
                            problems.push(TableProblem::NoColumn { collection: name.clone(), column: column.to_string() });
                        }
                    }
                }
                Ok(problems)
            })
            .map_err(TableCheckError::Read)?;
        if !problems.is_empty() {
            return Err(TableCheckError::Mismatch(problems));
        }
        Ok(())
    }

    /// The sequence number of the last commit.
    ///
    /// # Errors
    ///
    /// A SQLite failure.
    pub fn seq(&self) -> Result<u64, QueryError> {
        self.with_reader(read_seq)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let _ = self.writer.send(WriterCommand::Shutdown);
        if let Some(handle) = self.writer_thread.take() {
            let _ = handle.join();
        }
    }
}
