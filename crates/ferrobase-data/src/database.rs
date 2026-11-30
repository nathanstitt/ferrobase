//! The SQLite database: one writer thread, a few reader connections, a migration ledger.
use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    thread::JoinHandle,
};

use anyhow::Context;
use rusqlite::{types::ValueRef, Connection, TransactionBehavior};

use crate::{
    capture::{load_columns, to_changes, Capture},
    expr::{Expr, ExprError},
    scalar::{Row, Scalar, User},
    schema::{Collection, FieldType, Schema},
};

const READERS: usize = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub collection: String,
    pub old: Option<Row>,
    pub new: Option<Row>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    pub seq: u64,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HookError {
    Rejected(String),
    Timeout,
}

pub trait Hooks {
    fn before_create(&mut self, collection: &str, row: Row) -> Result<Row, HookError>;
    fn before_update(&mut self, collection: &str, new: Row, old: &Row) -> Result<Row, HookError>;
}

pub struct NoHooks;

impl Hooks for NoHooks {
    fn before_create(&mut self, _collection: &str, row: Row) -> Result<Row, HookError> {
        Ok(row)
    }

    fn before_update(&mut self, _collection: &str, new: Row, _old: &Row) -> Result<Row, HookError> {
        Ok(new)
    }
}

/// Runs on the writer thread, because a QuickJS runtime cannot move between threads.
pub type HooksFactory = Box<dyn FnOnce() -> Box<dyn Hooks> + Send>;

pub struct Options {
    pub hooks: HooksFactory,
    pub on_commit: Box<dyn Fn(Arc<Commit>) + Send>,
}

impl Default for Options {
    fn default() -> Self {
        Options { hooks: Box::new(|| Box::new(NoHooks)), on_commit: Box::new(|_| {}) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum QueryError {
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(String),
    #[error("invalid filter: {0}")]
    InvalidExpression(ExprError),
    #[error("storage error: {0}")]
    Storage(String),
}

fn storage(error: impl std::fmt::Display) -> QueryError {
    QueryError::Storage(error.to_string())
}

/// One change a client asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Insert { collection: String, row: Row },
    Update { collection: String, id: String, set: Row },
    Delete { collection: String, id: String },
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum WriteError {
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(String),
    #[error("the {op} rule of collection \"{collection}\" denies this write")]
    RuleDenied { collection: String, op: &'static str },
    #[error("collection \"{collection}\": {message}")]
    InvalidRow { collection: String, message: String },
    #[error("{0}")]
    HookRejected(String),
    #[error("a hook took too long")]
    HookTimeout,
    #[error("collection \"{collection}\": no row with id \"{id}\"")]
    NotFound { collection: String, id: String },
    #[error("collection \"{collection}\": a row with id \"{id}\" exists already")]
    Conflict { collection: String, id: String },
    #[error("storage error: {0}")]
    Storage(String),
}

impl WriteError {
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

fn write_storage(error: impl std::fmt::Display) -> WriteError {
    WriteError::Storage(error.to_string())
}

fn hook_error(error: HookError) -> WriteError {
    match error {
        HookError::Rejected(message) => WriteError::HookRejected(message),
        HookError::Timeout => WriteError::HookTimeout,
    }
}

fn unknown<'a>(schema: &'a Schema, collection: &str) -> Result<&'a Collection, WriteError> {
    schema.collections.get(collection).ok_or_else(|| WriteError::UnknownCollection(collection.to_string()))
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
        Err(payload) => Err(WriteError::HookRejected(format!("the hook panicked: {}", panic_message(payload)))),
    }
}

fn allow(collection: &str, op: &'static str, rule: Option<&Expr>, row: &Row, user: &User) -> Result<(), WriteError> {
    match rule {
        Some(rule) if rule.eval(row, user) => Ok(()),
        _ => Err(WriteError::RuleDenied { collection: collection.to_string(), op }),
    }
}

fn type_name(field_type: FieldType) -> &'static str {
    match field_type {
        FieldType::Text => "text",
        FieldType::Int => "an integer",
        FieldType::Real => "a number",
        FieldType::Bool => "a boolean",
    }
}

fn fits(field_type: FieldType, value: &Scalar) -> bool {
    matches!(
        (field_type, value),
        (_, Scalar::Null)
            | (FieldType::Text, Scalar::Text(_))
            | (FieldType::Int, Scalar::Int(_))
            | (FieldType::Real, Scalar::Real(_) | Scalar::Int(_))
            | (FieldType::Bool, Scalar::Bool(_))
    )
}

/// Each key must be a field with a value of the field's type. With `complete`, every field must be present.
fn check_types(name: &str, spec: &Collection, row: &Row, complete: bool) -> Result<(), WriteError> {
    let invalid = |message: String| WriteError::InvalidRow { collection: name.to_string(), message };
    for (field, value) in row {
        let Some(field_type) = spec.fields.get(field) else {
            return Err(invalid(format!("field \"{field}\" does not exist")));
        };
        if !fits(*field_type, value) {
            return Err(invalid(format!("field \"{field}\" must be {}", type_name(*field_type))));
        }
    }
    if matches!(row.get("id"), Some(Scalar::Null)) {
        return Err(invalid("field \"id\" must not be null".into()));
    }
    if complete {
        if let Some(field) = spec.fields.keys().find(|field| !row.contains_key(*field)) {
            return Err(invalid(format!("field \"{field}\" is missing")));
        }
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
        if let (Some(FieldType::Real), Scalar::Int(int)) = (spec.fields.get(field), &*value) {
            *value = Scalar::Real(*int as f64);
        }
    }
}

fn read_row(conn: &Connection, name: &str, spec: &Collection, id: &str) -> Result<Option<Row>, WriteError> {
    let rows = select_rows(conn, name, spec, "\"id\" = ?", &[Scalar::Text(id.to_string())]).map_err(write_storage)?;
    Ok(rows.into_iter().next())
}

fn sqlite_error(name: &str, id: &str, error: rusqlite::Error) -> WriteError {
    match &error {
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
                || failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            WriteError::Conflict { collection: name.to_string(), id: id.to_string() }
        }
        rusqlite::Error::SqliteFailure(failure, message)
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_NOTNULL
                || failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_CHECK =>
        {
            let detail = message.clone().unwrap_or_else(|| "a constraint failed".into());
            WriteError::InvalidRow { collection: name.to_string(), message: format!("row \"{id}\": {detail}") }
        }
        _ => WriteError::Storage(format!("collection \"{name}\", id \"{id}\": {error}")),
    }
}

fn insert_row(conn: &Connection, name: &str, spec: &Collection, row: &Row) -> Result<(), WriteError> {
    let fields: Vec<&String> = spec.fields.keys().collect();
    let columns: Vec<String> = fields.iter().map(|f| format!("\"{f}\"")).collect();
    let marks = vec!["?"; fields.len()].join(", ");
    let text = format!("INSERT INTO \"{name}\" ({}) VALUES ({marks})", columns.join(", "));
    let id = id_text(row);
    conn.execute(&text, rusqlite::params_from_iter(fields.iter().map(|f| &row[*f]))).map_err(|e| sqlite_error(name, &id, e))?;
    Ok(())
}

fn id_text(row: &Row) -> String {
    match row.get("id") {
        Some(Scalar::Text(id)) => id.clone(),
        _ => String::new(),
    }
}

fn update_row(conn: &Connection, name: &str, spec: &Collection, id: &str, new: &Row) -> Result<(), WriteError> {
    let fields: Vec<&String> = spec.fields.keys().filter(|f| *f != "id").collect();
    let mut assignments: Vec<String> = fields.iter().map(|f| format!("\"{f}\" = ?")).collect();
    assignments.push("\"_version\" = \"_version\" + 1".into());
    let text = format!("UPDATE \"{name}\" SET {} WHERE \"id\" = ?", assignments.join(", "));
    let id_value = Scalar::Text(id.to_string());
    let params = fields.iter().map(|f| &new[*f]).chain(std::iter::once(&id_value));
    let changed = conn.execute(&text, rusqlite::params_from_iter(params)).map_err(|e| sqlite_error(name, id, e))?;
    expect_one(changed, name, id)
}

fn delete_row(conn: &Connection, name: &str, id: &str) -> Result<(), WriteError> {
    let text = format!("DELETE FROM \"{name}\" WHERE \"id\" = ?");
    let changed = conn.execute(&text, [id]).map_err(|e| sqlite_error(name, id, e))?;
    expect_one(changed, name, id)
}

fn expect_one(changed: usize, name: &str, id: &str) -> Result<(), WriteError> {
    if changed == 1 {
        Ok(())
    } else {
        Err(WriteError::NotFound { collection: name.to_string(), id: id.to_string() })
    }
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

enum WriterCommand {
    Write { user: User, ops: Vec<Op>, reply: Sender<Result<u64, WriteError>> },
    Migrate { package: String, dir: PathBuf, reply: Sender<anyhow::Result<Vec<String>>> },
    Shutdown,
}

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

fn open_writer_connection(dir: &Path) -> anyhow::Result<Connection> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create the data directory {}", dir.display()))?;
    let path = db_path(dir);
    let conn = Connection::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS _migrations (package TEXT NOT NULL, name TEXT NOT NULL, applied_at TEXT NOT NULL, PRIMARY KEY (package, name));
         CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         INSERT OR IGNORE INTO _meta (key, value) VALUES ('seq', 0);",
    )
    .with_context(|| format!("cannot set up {}", path.display()))?;
    Ok(conn)
}

fn open_reader(dir: &Path) -> anyhow::Result<Connection> {
    let path = db_path(dir);
    let conn = Connection::open(&path).with_context(|| format!("cannot open a reader on {}", path.display()))?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

fn run_migrations(conn: &mut Connection, package: &str, dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    let entries = std::fs::read_dir(dir).with_context(|| format!("cannot read the migrations directory {}", dir.display()))?;
    for entry in entries {
        let path = entry.with_context(|| format!("cannot list {}", dir.display()))?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("sql") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("the migration file name {} is not valid UTF-8", path.display()))?;
        names.push(name.to_string());
    }
    names.sort();

    let mut applied = Vec::new();
    for name in names {
        let done: bool = conn
            .query_row("SELECT EXISTS (SELECT 1 FROM _migrations WHERE package = ?1 AND name = ?2)", [package, &name], |r| r.get(0))
            .with_context(|| format!("cannot read the migration ledger for {name}"))?;
        if done {
            continue;
        }
        let sql = std::fs::read_to_string(dir.join(&name)).with_context(|| format!("cannot read the migration {name}"))?;
        let tx = conn.transaction().with_context(|| format!("migration {name}: cannot start a transaction"))?;
        tx.execute_batch(&sql).with_context(|| format!("migration {name} of package \"{package}\" failed"))?;
        tx.execute("INSERT INTO _migrations (package, name, applied_at) VALUES (?1, ?2, datetime('now'))", [package, &name])
            .with_context(|| format!("migration {name}: cannot write the ledger row"))?;
        tx.commit().with_context(|| format!("migration {name}: cannot commit"))?;
        applied.push(name);
    }
    Ok(applied)
}

fn writer_loop(
    mut conn: Connection,
    schema: Arc<Schema>,
    mut columns: BTreeMap<String, Vec<String>>,
    commands: mpsc::Receiver<WriterCommand>,
    options: Options,
) {
    let Options { hooks, on_commit } = options;
    // The factory must run here, on this thread.
    let mut hooks = hooks();
    let capture = Capture::default();
    capture.install(&conn);
    while let Ok(command) = commands.recv() {
        match command {
            WriterCommand::Write { ops, reply, .. } if ops.is_empty() => {
                let _ = reply.send(read_seq(&conn).map_err(write_storage));
            }
            WriterCommand::Write { user, ops, reply } => {
                // A change from before this batch must never reach this batch's commit.
                capture.clear();
                let result = write_batch(&mut conn, &schema, hooks.as_mut(), &user, ops);
                let answer = match result {
                    Ok(seq) => {
                        let raw = capture.take();
                        let commit = Arc::new(Commit { seq, changes: to_changes(raw, &schema, &columns) });
                        // The commit is durable: a failing listener must not turn it into an error.
                        if std::panic::catch_unwind(AssertUnwindSafe(|| on_commit(commit))).is_err() {
                            eprintln!("ferrobase: the on_commit callback panicked for sequence number {seq}");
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
            WriterCommand::Migrate { package, dir, reply } => {
                let mut result = run_migrations(&mut conn, &package, &dir);
                // A migration makes no change events: what its SQL changed is dropped.
                capture.clear();
                match load_columns(&conn, &schema) {
                    Ok(fresh) => columns = fresh,
                    Err(error) if result.is_ok() => {
                        result = Err(anyhow::Error::new(error).context("cannot read the table columns after the migration"));
                    }
                    Err(_) => {}
                }
                let _ = reply.send(result);
            }
            WriterCommand::Shutdown => break,
        }
    }
}

fn read_value(value: ValueRef<'_>, field_type: FieldType) -> Result<Scalar, String> {
    Ok(match (value, field_type) {
        (ValueRef::Null, _) => Scalar::Null,
        (ValueRef::Integer(i), FieldType::Int) => Scalar::Int(i),
        (ValueRef::Integer(i), FieldType::Bool) => Scalar::Bool(i != 0),
        #[expect(
            clippy::cast_precision_loss,
            reason = "a real field holds an f64 like SQLite's REAL; an integer beyond 2^53 rounds, as SQLite rounds it"
        )]
        (ValueRef::Integer(i), FieldType::Real) => Scalar::Real(i as f64),
        (ValueRef::Real(r), FieldType::Real) => Scalar::Real(r),
        (ValueRef::Text(t), FieldType::Text) => Scalar::Text(String::from_utf8(t.to_vec()).map_err(|e| e.to_string())?),
        (other, expected) => return Err(format!("a stored {:?} value does not fit the field type {expected:?}", other.data_type())),
    })
}

fn select_rows(conn: &Connection, name: &str, collection: &Collection, sql: &str, params: &[Scalar]) -> Result<Vec<Row>, QueryError> {
    let columns: Vec<String> = collection.fields.keys().map(|f| format!("\"{f}\"")).collect();
    let text = format!("SELECT {}, \"_version\" FROM \"{name}\" WHERE {sql} ORDER BY \"id\"", columns.join(", "));
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
    let mut out = Vec::new();
    while let Some(raw) = rows.next().map_err(storage)? {
        let mut row = Row::new();
        for (index, (field, field_type)) in collection.fields.iter().enumerate() {
            let value = read_value(raw.get_ref(index).map_err(storage)?, *field_type)
                .map_err(|e| QueryError::Storage(format!("collection \"{name}\", field \"{field}\": {e}")))?;
            row.insert(field.clone(), value);
        }
        let version: i64 = raw.get(collection.fields.len()).map_err(storage)?;
        row.insert("_version".into(), Scalar::Int(version));
        out.push(row);
    }
    Ok(out)
}

fn read_seq(conn: &Connection) -> Result<u64, QueryError> {
    let seq: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).map_err(storage)?;
    u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))
}

impl Database {
    pub fn open(dir: &Path, schema: Schema, options: Options) -> anyhow::Result<Database> {
        schema.validate()?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let (writer, commands) = mpsc::channel();
        let data_dir = dir.to_path_buf();
        let schema = Arc::new(schema);
        let writer_schema = schema.clone();
        let writer_thread = std::thread::Builder::new().name("ferrobase-writer".into()).spawn(move || {
            let opened = open_writer_connection(&data_dir).and_then(|conn| {
                let columns = load_columns(&conn, &writer_schema).context("cannot read the table columns")?;
                Ok((conn, columns))
            });
            match opened {
                Ok((conn, columns)) => {
                    let _ = ready_tx.send(Ok(()));
                    writer_loop(conn, writer_schema, columns, commands, options);
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                }
            }
        })?;
        ready_rx.recv().context("the writer thread stopped before it was ready")??;
        let readers = (0..READERS).map(|_| open_reader(dir)).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Database { dir: dir.to_path_buf(), schema, writer, writer_thread: Some(writer_thread), readers: Mutex::new(readers) })
    }

    pub fn migrate(&self, package: &str, migrations_dir: &Path) -> anyhow::Result<Vec<String>> {
        let (reply, answer) = mpsc::channel();
        self.writer
            .send(WriterCommand::Migrate { package: package.to_string(), dir: migrations_dir.to_path_buf(), reply })
            .map_err(|_| anyhow::anyhow!("the writer thread has stopped"))?;
        answer.recv().context("the writer thread stopped during the migration")?
    }

    /// Takes a reader from the pool, or opens one more when all are in use.
    fn with_reader<T>(&self, work: impl FnOnce(&Connection) -> Result<T, QueryError>) -> Result<T, QueryError> {
        let pooled = self.readers.lock().map_err(storage)?.pop();
        let conn = match pooled {
            Some(conn) => conn,
            None => open_reader(&self.dir).map_err(storage)?,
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

    pub fn query(&self, user: &User, collection: &str, filter: Option<&Expr>) -> Result<Snapshot, QueryError> {
        let definition = self.schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.to_string()))?;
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
    /// Blocks until the writer thread answers; `on_commit` has run by then.
    pub fn write(&self, user: &User, ops: Vec<Op>) -> Result<u64, WriteError> {
        let (reply, answer) = mpsc::channel();
        self.writer
            .send(WriterCommand::Write { user: user.clone(), ops, reply })
            .map_err(|_| WriteError::Storage("the writer thread has stopped".into()))?;
        answer.recv().map_err(|_| WriteError::Storage("the writer thread stopped during the write".into()))?
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Checks, after the migrations, that each collection of the schema has a table with a column for
    /// each declared field and a `_version` column. The migration declares them; the server reads and
    /// writes them all, so a missing one would fail later, at the first query or write.
    pub fn check_tables(&self) -> anyhow::Result<()> {
        let schema = self.schema.clone();
        let problems = self
            .with_reader(|conn| {
                let mut problems = Vec::new();
                for (name, collection) in &schema.collections {
                    // The name passed the schema's name check, so it is safe as a quoted identifier.
                    let mut statement = conn.prepare(&format!("PRAGMA table_info(\"{name}\")")).map_err(storage)?;
                    let columns = statement
                        .query_map([], |r| r.get::<_, String>(1))
                        .map_err(storage)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(storage)?;
                    if columns.is_empty() {
                        problems.push(format!("collection \"{name}\" has no table; a migration must create it"));
                        continue;
                    }
                    for column in collection.fields.keys().map(String::as_str).chain(std::iter::once("_version")) {
                        if !columns.iter().any(|c| c == column) {
                            problems.push(format!("collection \"{name}\": the table has no column \"{column}\"; a migration must add it"));
                        }
                    }
                }
                Ok(problems)
            })
            .map_err(|e| anyhow::anyhow!("cannot read the tables: {e}"))?;
        if !problems.is_empty() {
            anyhow::bail!("the tables do not match the schema: {}", problems.join("; "));
        }
        Ok(())
    }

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
