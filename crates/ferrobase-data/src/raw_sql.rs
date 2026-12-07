//! Raw SQL of server code (spec section 6.5): one statement with bound values, under SQLite's authorizer and
//! progress handler.
//!
//! The authorizer is an allow-list: each action that is not named here is refused, so an action that a later
//! SQLite adds is refused too. It refuses the schema (each `CREATE`, `DROP`, `ALTER`, `REINDEX`, `ANALYZE`), each
//! `PRAGMA` (also the table-valued `pragma_*` functions), `ATTACH`, `DETACH`, the statements of a transaction and of
//! a savepoint, a write to a table whose name starts with `_` or `sqlite_` or that is not in `main`, an update of
//! `_seq` or `_version`, and each function that is not on [`ALLOWED_SQL_FUNCTIONS`]. A statement that the authorizer
//! does not see at all (an empty text, a comment, `VACUUM`) is refused too. Reads are permitted, also of the
//! server's tables and of `sqlite_schema`: spec section 15.2 forbids only a raw write to them.
//!
//! The authorizer and the progress handler are on from before the statement is prepared until it is finalized (a
//! [`Fence`] removes them when it is dropped, also on an error or a panic). No statement of the server is prepared
//! in that time, so the server's own statements never run under them; and a statement that SQLite prepares again
//! while it runs (after a change of the schema by another connection) is prepared again under them. A raw
//! statement is always prepared with `prepare`, never taken from the statement cache.
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError, mpsc::Sender},
    time::Instant,
};

use rusqlite::{
    Connection, ErrorCode, Statement,
    hooks::{AuthAction, AuthContext, Authorization, TransactionOperation},
    types::{ToSqlOutput, ValueRef},
};

use crate::{
    capture::{Capture, RawMark, check_new_rows},
    database::{Begun, Deadline, Feed, HookTimer, Tools, WriteError, begin_batch, finish_batch, transaction_gone, write_storage},
    scalar::MAX_INT,
    schema::Schema,
    server_read::MAX_FIND_ROWS,
    session::{DbError, Limit, Origin},
};

/// A bound value of a raw statement. An array or an object of JS arrives as `Text` with its JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    /// `null`.
    Null,
    /// A boolean; SQLite stores it as 0 or 1.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A real number.
    Real(f64),
    /// A text; also the JSON text of an array or an object.
    Text(String),
}

impl rusqlite::ToSql for SqlValue {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            SqlValue::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            SqlValue::Bool(flag) => ToSqlOutput::Borrowed(ValueRef::Integer(i64::from(*flag))),
            SqlValue::Int(int) => ToSqlOutput::Borrowed(ValueRef::Integer(*int)),
            SqlValue::Real(real) => ToSqlOutput::Borrowed(ValueRef::Real(*real)),
            SqlValue::Text(text) => ToSqlOutput::Borrowed(ValueRef::Text(text.as_bytes())),
        })
    }
}

/// One result row of a raw statement: an object keyed by column name.
pub type SqlRow = serde_json::Map<String, serde_json::Value>;

/// The most bytes of the result of one raw statement: the column names and the values, as a JSON text counts them
/// about. A larger result is `too_many_rows`: the caller narrows it as it narrows too many rows.
pub const MAX_SQL_RESULT_BYTES: usize = 16 * 1_048_576;

/// The functions that a raw statement may call: SQLite's built-in functions that read only their arguments, the
/// database and the clock. The lists cover each function of the bundled SQLite (`pragma_function_list`); a test
/// fails when a new SQLite adds one, until it is put in one of the two lists.
pub const ALLOWED_SQL_FUNCTIONS: &[&str] = &[
    "->",
    "->>",
    "abs",
    "avg",
    "bm25",
    "changes",
    "char",
    "coalesce",
    "concat",
    "concat_ws",
    "count",
    "cume_dist",
    "current_date",
    "current_time",
    "current_timestamp",
    "date",
    "datetime",
    "dense_rank",
    "first_value",
    "format",
    "fts5_get_locale",
    "fts5_insttoken",
    "fts5_locale",
    "fts5_source_id",
    "glob",
    "group_concat",
    "hex",
    "highlight",
    "if",
    "ifnull",
    "iif",
    "instr",
    "json",
    "json_array",
    "json_array_length",
    "json_error_position",
    "json_extract",
    "json_group_array",
    "json_group_object",
    "json_insert",
    "json_object",
    "json_patch",
    "json_pretty",
    "json_quote",
    "json_remove",
    "json_replace",
    "json_set",
    "json_type",
    "json_valid",
    "jsonb",
    "jsonb_array",
    "jsonb_extract",
    "jsonb_group_array",
    "jsonb_group_object",
    "jsonb_insert",
    "jsonb_object",
    "jsonb_patch",
    "jsonb_remove",
    "jsonb_replace",
    "jsonb_set",
    "julianday",
    "lag",
    "last_insert_rowid",
    "last_value",
    "lead",
    "length",
    "like",
    "likelihood",
    "likely",
    "lower",
    "ltrim",
    "match",
    "matchinfo",
    "max",
    "min",
    "nth_value",
    "ntile",
    "nullif",
    "octet_length",
    "offsets",
    "percent_rank",
    "printf",
    "quote",
    "random",
    "randomblob",
    "rank",
    "replace",
    "round",
    "row_number",
    "rtreecheck",
    "rtreedepth",
    "rtreenode",
    "rtrim",
    "sign",
    "snippet",
    "soundex",
    "sqlite_compileoption_get",
    "sqlite_compileoption_used",
    "sqlite_source_id",
    "sqlite_version",
    "strftime",
    "string_agg",
    "substr",
    "substring",
    "subtype",
    "sum",
    "time",
    "timediff",
    "total",
    "total_changes",
    "trim",
    "typeof",
    "unhex",
    "unicode",
    "unistr",
    "unistr_quote",
    "unixepoch",
    "unlikely",
    "upper",
    "zeroblob",
];

/// The functions of the bundled SQLite that a raw statement may not call: they load code (`load_extension`), give or
/// take a pointer (`fts3_tokenizer`, `fts5`), change a full-text index (`optimize`), or write to the log of the
/// server (`sqlite_log`).
pub const DENIED_SQL_FUNCTIONS: &[&str] = &["fts3_tokenizer", "fts5", "load_extension", "optimize", "sqlite_log"];

/// The name of the savepoint of a raw statement on the writer.
const SAVEPOINT: &str = "raw_sql";

/// Instructions of SQLite between two calls of the progress handler (the number of the facts of Task 1).
const PROGRESS_STEP: i32 = 1000;

/// How a raw statement failed: a refusal goes to the caller and the transaction goes on; a fatal error fails the
/// transaction (the limit ended, or SQLite failed in a way that can have ended the transaction).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RawFailure {
    Refused(DbError),
    Fatal(WriteError),
}

impl RawFailure {
    /// The error as the caller gets it.
    pub(crate) fn into_db_error(self) -> DbError {
        match self {
            RawFailure::Refused(error) => error,
            RawFailure::Fatal(error) => DbError::from(&error),
        }
    }
}

fn refused(code: &'static str, message: String, field: Option<String>) -> RawFailure {
    RawFailure::Refused(DbError { code, message, field, reason: None })
}

fn forbidden(message: impl Into<String>) -> RawFailure {
    refused("forbidden_sql", message.into(), None)
}

/// What the authorizer saw while a statement was prepared.
#[derive(Default)]
struct Seen {
    /// The number of actions.
    actions: usize,
    /// The first refused action, as the message of `forbidden_sql`.
    denied: Option<String>,
}

/// Whether raw SQL may write the table `table` of the database `database`: a table of `main` whose name does not
/// start with `_` (the server's tables) or `sqlite_` (SQLite's own tables).
fn writable(table: &str, database: Option<&str>) -> Result<(), String> {
    if database != Some("main") {
        return Err(format!("raw SQL cannot write the table \"{table}\": it is not in the main database"));
    }
    if table.starts_with('_') {
        return Err(format!("raw SQL cannot write the server table \"{table}\""));
    }
    if table.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("sqlite_")) {
        return Err(format!("raw SQL cannot write the SQLite table \"{table}\""));
    }
    Ok(())
}

/// The allow-list of the authorizer. The message of a refusal names the action and its table, column or function,
/// and never a value of the statement (a `PRAGMA` value, a file name).
fn judge(context: &AuthContext<'_>) -> Result<(), String> {
    match context.action {
        AuthAction::Select | AuthAction::Recursive => Ok(()),
        AuthAction::Read { table_name, .. } => {
            let lower = table_name.to_ascii_lowercase();
            if lower.starts_with("pragma_") || lower == "dbstat" {
                Err(format!("raw SQL cannot read \"{table_name}\": it is a PRAGMA or a view of the file"))
            } else {
                Ok(())
            }
        }
        AuthAction::Function { function_name } => {
            if ALLOWED_SQL_FUNCTIONS.iter().any(|allowed| allowed.eq_ignore_ascii_case(function_name)) {
                Ok(())
            } else {
                Err(format!("raw SQL cannot call the function \"{function_name}\""))
            }
        }
        AuthAction::Insert { table_name } | AuthAction::Delete { table_name } => writable(table_name, context.database_name),
        AuthAction::Update { table_name, column_name } => {
            writable(table_name, context.database_name)?;
            if ["_seq", "_version"].iter().any(|system| system.eq_ignore_ascii_case(column_name)) {
                return Err(format!("raw SQL cannot update the column \"{column_name}\" of \"{table_name}\""));
            }
            Ok(())
        }
        AuthAction::Pragma { pragma_name, .. } => Err(format!("raw SQL cannot run PRAGMA \"{pragma_name}\"")),
        AuthAction::Attach { .. } => Err("raw SQL cannot attach a database".into()),
        AuthAction::Detach { database_name } => Err(format!("raw SQL cannot detach the database \"{database_name}\"")),
        AuthAction::Transaction { operation } => {
            // SQLite names `COMMIT` and `END` with no operation that rusqlite knows (`Unknown`).
            let what = match operation {
                TransactionOperation::Begin => "begin",
                TransactionOperation::Rollback => "roll back",
                _ => "commit or end",
            };
            Err(format!("raw SQL cannot {what} a transaction"))
        }
        AuthAction::Savepoint { .. } => Err("raw SQL cannot use a savepoint".into()),
        AuthAction::CreateIndex { table_name, .. }
        | AuthAction::CreateTable { table_name, .. }
        | AuthAction::CreateTempIndex { table_name, .. }
        | AuthAction::CreateTempTable { table_name, .. }
        | AuthAction::CreateTempTrigger { table_name, .. }
        | AuthAction::CreateTrigger { table_name, .. }
        | AuthAction::CreateVtable { table_name, .. }
        | AuthAction::DropIndex { table_name, .. }
        | AuthAction::DropTable { table_name, .. }
        | AuthAction::DropTempIndex { table_name, .. }
        | AuthAction::DropTempTable { table_name, .. }
        | AuthAction::DropTempTrigger { table_name, .. }
        | AuthAction::DropTrigger { table_name, .. }
        | AuthAction::DropVtable { table_name, .. }
        | AuthAction::AlterTable { table_name, .. }
        | AuthAction::Analyze { table_name } => Err(format!("raw SQL cannot change the schema (table \"{table_name}\")")),
        AuthAction::CreateTempView { view_name, .. }
        | AuthAction::CreateView { view_name, .. }
        | AuthAction::DropTempView { view_name, .. }
        | AuthAction::DropView { view_name, .. } => Err(format!("raw SQL cannot change the schema (view \"{view_name}\")")),
        AuthAction::Reindex { index_name } => Err(format!("raw SQL cannot change the schema (index \"{index_name}\")")),
        _ => Err("raw SQL cannot do an action that is not on the allow-list of the authorizer".into()),
    }
}

/// The authorizer and the progress handler on a connection while it lives. The drop removes both, also when the
/// owner returns early or panics.
struct Fence<'c> {
    conn: &'c Connection,
    seen: Arc<Mutex<Seen>>,
}

impl<'c> Fence<'c> {
    /// Installs the authorizer and a progress handler that stops a statement at `end` on the clock of `timer`.
    fn install(conn: &'c Connection, end: Instant, timer: Arc<dyn HookTimer>) -> Fence<'c> {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let sink = seen.clone();
        conn.authorizer(Some(move |context: AuthContext<'_>| {
            let mut seen = sink.lock().unwrap_or_else(PoisonError::into_inner);
            seen.actions += 1;
            match judge(&context) {
                Ok(()) => Authorization::Allow,
                Err(message) => {
                    seen.denied.get_or_insert(message);
                    Authorization::Deny
                }
            }
        }));
        conn.progress_handler(PROGRESS_STEP, Some(move || timer.now() >= end));
        Fence { conn, seen }
    }

    /// The count of actions so far and the first refusal.
    fn seen(&self) -> (usize, Option<String>) {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        (seen.actions, seen.denied.clone())
    }
}

impl Drop for Fence<'_> {
    fn drop(&mut self) {
        self.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        self.conn.progress_handler(PROGRESS_STEP, None::<fn() -> bool>);
    }
}

/// A raw statement that the authorizer passed, with its values bound. The statement is dropped (finalized) before
/// the fence.
pub(crate) struct Prepared<'c> {
    statement: Statement<'c>,
    limit: Limit,
    _fence: Fence<'c>,
}

/// Prepares `text` under the authorizer and binds `params`. The progress handler stops the statement at `end`.
///
/// # Errors
///
/// `forbidden_sql` for a refused action, for a text that is not exactly one statement, and for values that do not
/// fit the statement's `?` markers (each marker must be a plain `?`); `storage` (a refusal: nothing ran) when SQLite
/// cannot prepare the text.
pub(crate) fn prepare_raw<'c>(
    conn: &'c Connection,
    text: &str,
    params: &[SqlValue],
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
) -> Result<Prepared<'c>, RawFailure> {
    let fence = Fence::install(conn, end.at, timer.clone());
    let prepared = conn.prepare(text);
    let (actions, denied) = fence.seen();
    if let Some(message) = denied {
        return Err(forbidden(message));
    }
    let mut statement = match prepared {
        Ok(statement) => statement,
        Err(rusqlite::Error::MultipleStatement) => return Err(forbidden("one statement for each call")),
        Err(error) => return Err(refused("storage", format!("the statement cannot be prepared: {error}"), None)),
    };
    if actions == 0 {
        // An empty text or a comment has no statement; `VACUUM` has no action that the authorizer sees.
        return Err(forbidden("one statement for each call: the text has no statement that the authorizer can check"));
    }
    let count = statement.parameter_count();
    if count != params.len() {
        return Err(forbidden(format!("the statement has {count} markers and the call gives {} values", params.len())));
    }
    if (1..=count).any(|index| statement.parameter_name(index).is_some()) {
        return Err(forbidden("each marker of a raw statement must be a plain ?"));
    }
    for (index, value) in params.iter().enumerate() {
        statement
            .raw_bind_parameter(index + 1, value)
            .map_err(|error| refused("storage", format!("a value cannot be bound: {error}"), None))?;
    }
    Ok(Prepared { statement, limit: end.limit, _fence: fence })
}

/// The JSON value of one result column, or `invalid_row` that names the column.
fn json_value(column: &str, value: ValueRef<'_>) -> Result<serde_json::Value, RawFailure> {
    let invalid = |why: &str| refused("invalid_row", format!("the column \"{column}\" {why}"), Some(column.to_string()));
    match value {
        ValueRef::Null => Ok(serde_json::Value::Null),
        ValueRef::Integer(int) if (-MAX_INT..=MAX_INT).contains(&int) => Ok(int.into()),
        ValueRef::Integer(_) => Err(invalid("holds an integer outside the safe range of a JS number (±(2^53 - 1))")),
        ValueRef::Real(real) => {
            serde_json::Number::from_f64(real).map(serde_json::Value::Number).ok_or_else(|| invalid("holds a real that is not finite"))
        }
        ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => Ok(text.into()),
            Err(_) => Err(invalid("holds text that is not UTF-8")),
        },
        ValueRef::Blob(_) => Err(invalid("is a blob: a blob column cannot be returned")),
    }
}

/// About the bytes of a value in a JSON text.
fn json_size(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => text.len() + 2,
        _ => 8,
    }
}

/// The error of a failed step: the limit is fatal (`hook_timeout`); a constraint of the table is a refusal of the
/// statement (`conflict` for a key, else `invalid_row`); any other failure of SQLite is fatal (`storage`).
fn step_error(error: rusqlite::Error, limit: Limit) -> RawFailure {
    let rusqlite::Error::SqliteFailure(failure, message) = &error else {
        return RawFailure::Fatal(write_storage(format!("a raw statement failed: {error}")));
    };
    let detail = || message.clone().unwrap_or_else(|| failure.to_string());
    match (failure.code, failure.extended_code) {
        (ErrorCode::OperationInterrupted, _) => {
            tracing::error!(event = "hook_timeout", limit = limit.as_str(), "a raw statement did not end in time; it is stopped");
            RawFailure::Fatal(WriteError::HookTimeout { limit })
        }
        (_, rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE) => {
            refused("conflict", format!("a raw statement broke a key of its table: {}", detail()), None)
        }
        (ErrorCode::ConstraintViolation, _) => {
            refused("invalid_row", format!("a raw statement broke a constraint of its table: {}", detail()), None)
        }
        _ => RawFailure::Fatal(write_storage(format!("a raw statement failed: {error}"))),
    }
}

impl Prepared<'_> {
    /// Whether the statement only reads (`sqlite3_stmt_readonly`).
    pub(crate) fn readonly(&self) -> bool {
        self.statement.readonly()
    }

    /// Runs the statement and returns its rows. While it runs, `capture` (on the writer) records each change with the
    /// raw mark.
    ///
    /// # Errors
    ///
    /// `invalid_row` for a value that a JS caller cannot get, or two columns of one name; `too_many_rows` above
    /// [`MAX_FIND_ROWS`] rows or [`MAX_SQL_RESULT_BYTES`]; the errors of `step_error`.
    pub(crate) fn run(mut self, capture: Option<&Capture>) -> Result<Vec<SqlRow>, RawFailure> {
        let names: Vec<String> = self.statement.column_names().into_iter().map(str::to_string).collect();
        let mut unique = BTreeSet::new();
        if let Some(twice) = names.iter().find(|name| !unique.insert(name.as_str())) {
            return Err(refused(
                "invalid_row",
                format!("two columns have the name \"{twice}\": give each its own name"),
                Some(twice.clone()),
            ));
        }
        let _mark: Option<RawMark> = capture.map(Capture::raw_mark);
        let limit = self.limit;
        let mut rows = self.statement.raw_query();
        let mut out = Vec::new();
        let mut bytes = 0_usize;
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(error) => return Err(step_error(error, limit)),
            };
            if out.len() == MAX_FIND_ROWS {
                return Err(refused("too_many_rows", format!("the result has more than {MAX_FIND_ROWS} rows"), None));
            }
            let mut object = SqlRow::new();
            for (index, name) in names.iter().enumerate() {
                let value = row.get_ref(index).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
                let value = json_value(name, value)?;
                bytes = bytes.saturating_add(name.len() + 4 + json_size(&value));
                object.insert(name.clone(), value);
            }
            if bytes > MAX_SQL_RESULT_BYTES {
                return Err(refused("too_many_rows", format!("the result has more than {MAX_SQL_RESULT_BYTES} bytes"), None));
            }
            out.push(object);
        }
        Ok(out)
    }
}

/// One raw statement of server code on `conn`: `prepare_raw`, then `run`. With `capture` (the writer), each change
/// has the raw mark. `end` is the end of the time of the statement on the clock of `timer`.
///
/// # Errors
///
/// As `prepare_raw` and `Prepared::run`.
pub(crate) fn run_raw(
    conn: &Connection,
    text: &str,
    params: &[SqlValue],
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    capture: Option<&Capture>,
) -> Result<Vec<SqlRow>, RawFailure> {
    prepare_raw(conn, text, params, end, timer)?.run(capture)
}

/// A raw statement on the writer's open transaction, in a savepoint: the changes of a refused or failed statement
/// are undone and the capture forgets them, so the transaction goes on. After the statement each row that it left
/// in a collection must be one that the change feed can send (`check_new_rows`). A fatal error runs no statement
/// after it: the transaction rolls back as a whole.
///
/// # Errors
///
/// As `run_raw`, `invalid_row` of `check_new_rows`, and a fatal `storage` error when the savepoint fails or SQLite
/// ended the transaction.
pub(crate) fn raw_on_writer(
    conn: &Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    text: &str,
    params: &[SqlValue],
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
) -> Result<Vec<SqlRow>, RawFailure> {
    let start = feed.capture.recorded();
    conn.execute_batch(&format!("SAVEPOINT {SAVEPOINT}")).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
    let result = run_raw(conn, text, params, end, timer, Some(feed.capture))
        .and_then(|rows| check_new_rows(feed, schema, start).map(|()| rows).map_err(|error| RawFailure::Refused(DbError::from(&error))));
    // A fatal error first: SQLite rolls the whole transaction back when it stops a write, and the cause is the limit.
    let result = match result {
        Err(RawFailure::Fatal(error)) => return Err(RawFailure::Fatal(error)),
        Err(RawFailure::Refused(error)) => Err(error),
        Ok(rows) => Ok(rows),
    };
    if let Some(gone) = transaction_gone(conn) {
        return Err(RawFailure::Fatal(gone));
    }
    match result {
        Ok(rows) => {
            conn.execute_batch(&format!("RELEASE {SAVEPOINT}")).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
            Ok(rows)
        }
        Err(error) => {
            conn.execute_batch(&format!("ROLLBACK TO {SAVEPOINT}; RELEASE {SAVEPOINT}"))
                .map_err(|undo| RawFailure::Fatal(write_storage(undo)))?;
            feed.capture.truncate(start);
            Err(RawFailure::Refused(error))
        }
    }
}

/// A raw statement that writes, for the writer thread (`Database::sql` outside a transaction).
pub(crate) struct SqlCommand {
    pub(crate) origin: Origin,
    pub(crate) text: String,
    pub(crate) params: Vec<SqlValue>,
    pub(crate) span: tracing::Span,
    pub(crate) reply: Sender<Result<Vec<SqlRow>, DbError>>,
}

/// Runs one raw statement as its own write transaction: `begin_batch`, `raw_on_writer`, `finish_batch`. Its time ends
/// at the limit of `db.transaction` from its start. Returns the commit's number (`None` when the statement changed no
/// row: no commit, as an empty batch) and the rows. On an error the transaction rolls back when it is dropped.
///
/// # Errors
///
/// The error of the statement, or of the begin or the commit.
pub(crate) fn run_sql_command(
    conn: &mut Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    tools: Tools<'_>,
    command: &SqlCommand,
    at: i64,
) -> Result<(Option<u64>, Vec<SqlRow>), DbError> {
    let (tx, seq) = match begin_batch(conn, None) {
        Ok(Begun::Open(tx, seq)) => (tx, seq),
        Ok(Begun::Replayed(_)) => return Err(DbError::from(&write_storage("a raw statement with no write key was replayed"))),
        Err(error) => return Err(DbError::from(&error)),
    };
    let end = Deadline::after(tools.timer.as_ref(), tools.limits.db_transaction, Limit::DbTransaction);
    let rows = raw_on_writer(&tx, schema, feed, &command.text, &command.params, end, tools.timer).map_err(RawFailure::into_db_error)?;
    if feed.capture.recorded() == 0 {
        // "No change, no commit": the transaction rolls back when it is dropped.
        return Ok((None, rows));
    }
    let seq = finish_batch(tx, feed, seq, at, None).map_err(|error| DbError::from(&error))?;
    Ok((Some(seq), rows))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::database::SystemTimer;

    fn timer() -> Arc<dyn HookTimer> {
        Arc::new(SystemTimer)
    }

    fn far() -> Deadline {
        Deadline::after(&SystemTimer, Duration::from_secs(3600), Limit::DbTransaction)
    }

    fn connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE app_notes (id TEXT PRIMARY KEY, title TEXT)").unwrap();
        conn
    }

    /// The fence is removed after a refusal, after a success and after a panic: the next statement of the server
    /// runs with no authorizer and no progress handler.
    #[test]
    fn the_fence_is_removed_after_each_end_also_a_panic() {
        let conn = connection();
        let refusal = run_raw(&conn, "CREATE TABLE x (a)", &[], far(), &timer(), None).unwrap_err();
        assert!(matches!(refusal, RawFailure::Refused(DbError { code: "forbidden_sql", .. })), "{refusal:?}");
        conn.execute_batch("CREATE TABLE after_refusal (a)").expect("no authorizer after a refusal");
        assert_eq!(run_raw(&conn, "SELECT 1 AS one", &[], far(), &timer(), None).unwrap().len(), 1);
        conn.execute_batch("CREATE TABLE after_success (a)").expect("no authorizer after a success");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _fence = Fence::install(&conn, Instant::now(), timer());
            panic!("a panic while the fence is on");
        }));
        assert!(panicked.is_err());
        conn.execute_batch("CREATE TABLE after_panic (a)").expect("no authorizer after a panic");
        // A deadline that passed: with the handler left on, this statement would be stopped.
        let past = Deadline::after(&SystemTimer, Duration::ZERO, Limit::DbTransaction);
        drop(Fence::install(&conn, past.at, timer()));
        let count: i64 = conn
            .query_row("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 100000) SELECT count(*) FROM c", [], |r| {
                r.get(0)
            })
            .expect("no progress handler after the fence");
        assert_eq!(count, 100_000);
    }

    /// A reader connection is opened with `query_only`: a write that came to it by a defect of the routing still
    /// fails there.
    #[test]
    fn a_write_on_a_reader_fails_because_the_reader_is_query_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Database::open(dir.path(), Schema::default(), crate::Options { wait_for_disk: false, ..crate::Options::default() })
            .unwrap();
        db.with_writer(|conn| conn.execute_batch("CREATE TABLE app_notes (id TEXT PRIMARY KEY, title TEXT)")).unwrap().unwrap();
        let failure = db
            .with_reader(|conn| Ok(run_raw(conn, "INSERT INTO app_notes (id, title) VALUES ('a', 'b')", &[], far(), &timer(), None)))
            .unwrap()
            .unwrap_err();
        assert!(matches!(&failure, RawFailure::Fatal(WriteError::Storage(text)) if text.contains("readonly")), "{failure:?}");
    }
}
