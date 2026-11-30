//! The SQLite database: one writer thread, a few reader connections, a migration ledger.
use std::{
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    thread::JoinHandle,
};

use anyhow::Context;
use rusqlite::{types::ValueRef, Connection};

use crate::{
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

enum WriterCommand {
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

fn writer_loop(mut conn: Connection, commands: mpsc::Receiver<WriterCommand>, options: Options) {
    let Options { hooks, on_commit } = options;
    // Task 4 uses the hooks and the commit callback; the factory must run here, on this thread.
    let _hooks = hooks();
    let _on_commit = on_commit;
    while let Ok(command) = commands.recv() {
        match command {
            WriterCommand::Migrate { package, dir, reply } => {
                let _ = reply.send(run_migrations(&mut conn, &package, &dir));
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
    Ok(seq as u64)
}

impl Database {
    pub fn open(dir: &Path, schema: Schema, options: Options) -> anyhow::Result<Database> {
        schema.validate()?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let (writer, commands) = mpsc::channel();
        let data_dir = dir.to_path_buf();
        let writer_thread = std::thread::Builder::new().name("ferrobase-writer".into()).spawn(move || match open_writer_connection(&data_dir) {
            Ok(conn) => {
                let _ = ready_tx.send(Ok(()));
                writer_loop(conn, commands, options);
            }
            Err(error) => {
                let _ = ready_tx.send(Err(error));
            }
        })?;
        ready_rx.recv().context("the writer thread stopped before it was ready")??;
        let readers = (0..READERS).map(|_| open_reader(dir)).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Database { dir: dir.to_path_buf(), schema: Arc::new(schema), writer, writer_thread: Some(writer_thread), readers: Mutex::new(readers) })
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
