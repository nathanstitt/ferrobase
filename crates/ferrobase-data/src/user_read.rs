//! A read with SQL as a user (`ctx.db.read`, design sections 3, 5 and 6 of plan user-sql-read): the assembly of one
//! statement from its pieces, and its prepare under the read layer of the authorizer.
//!
//! Server code sends pieces, not text: text, bound values, the fragment of a collection (`read.table`), a checked field
//! (`read.field`) and a checked alias (`read.alias`). [`assemble`] makes the statement:
//!
//! 1. The text pieces together are at most [`MAX_READ_TEXT_BYTES`]. Every text piece (also the separator of
//!    `read.join`, which comes as text) goes through `read_scan::scan_pieces`, with the table and view names of the
//!    read's connection (`sqlite_schema` and `sqlite_temp_schema`).
//! 2. A value becomes a numbered parameter `?N`; a collection becomes its fragment (`read_fragment`), with the read
//!    rule and the field rules of the user. The columns of a fragment are `id` and the fields of the collection: a
//!    fragment has no `_version` column. A field and an alias are checked by Rust again (an unknown name is
//!    `invalid_request`, ruling 21), and a collection that the package cannot address is `collection_not_a_peer`.
//! 3. Rust puts one space before and after each piece that is not text, so that a text piece never joins the token of
//!    the piece before it or after it (`?3` and `5` would be `?35`; `"a"` and `"b"` would be one name).
//!
//! The grant reads and the folded `exists` reads of the fragments run on the read's own connection, inside its
//! transaction (the snapshot of the read), before the read layer is on.
//!
//! [`prepare_read`] prepares the statement under the read layer of the authorizer chain, the progress handler and the
//! limits of `read_limits`. The read layer is an allow-list: `SELECT`, `RECURSIVE`, a `READ` of a table that a fragment
//! of the statement holds (in `main`) or of the table-valued `json_each` and `json_tree`, and a `FUNCTION` on
//! [`ALLOWED_SQL_FUNCTIONS`]. It refuses every other action: a write (`forbidden_sql` with reason `read_only`), each
//! `PRAGMA` (also `pragma_*` and `dbstat`), `ATTACH`, `DETACH`, each schema change, the statements of a transaction and a
//! savepoint, and each other function. After the prepare the statement must be read-only (`sqlite3_stmt_readonly`) and
//! the text exactly one statement; `VACUUM` is refused by its keyword (SQLite asks the authorizer nothing about it). A
//! write is refused three times: by the write pass of the scan, by the read layer and by the read-only check. The layers
//! of the connection (the guard of the auth tables) also judge each action.
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
};

use rusqlite::{
    Batch, Connection,
    hooks::{AuthAction, AuthContext},
    limits::Limit as SqlLimit,
};

use crate::{
    authorizer,
    database::{Deadline, HookTimer, QueryError, storage},
    names::CollectionName,
    raw_sql::{
        ALLOWED_SQL_FUNCTIONS, Fence, MAX_SQL_RESULT_BYTES, RawFailure, SqlRow, SqlScope, SqlValue, check_text, first_statement, forbidden,
        json_value, one_statement, refused, step_error, stopped_read, value_size,
    },
    read_fragment::{ReadScope, fragment},
    read_scan::{ScanRefusal, TableNames, scan_pieces},
    scalar::User,
    schema::Schema,
    session::{DbError, Limit},
};

/// The most bytes of the text pieces of one statement, together (before the fragments are put in).
pub const MAX_READ_TEXT_BYTES: usize = 512 * 1024;

/// The most bytes of a made statement (`SQLITE_LIMIT_SQL_LENGTH`).
pub const MAX_READ_STATEMENT_BYTES: usize = 2 * 1_048_576;

/// The most bound values of one statement, the values of the fragments included (`SQLITE_LIMIT_VARIABLE_NUMBER`).
pub const MAX_READ_VALUES: usize = 32_766;

/// The most bytes of the pattern of `LIKE` and `GLOB`, as in raw SQL: the match of a pattern with many `%` costs time
/// inside one call, where the progress handler does not run.
const MAX_LIKE_PATTERN_BYTES: i32 = 1000;

/// The most characters of an alias after its first.
const MAX_ALIAS_TAIL: usize = 63;

/// One piece of a read statement, as the JS half sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// SQL text of server code; it goes through the scan.
    Text(String),
    /// The value at this index of the values of the statement: a numbered parameter.
    Value(usize),
    /// The fragment of a collection: the rows and the values that the user may read.
    Table(CollectionName),
    /// The quoted name of a field of a collection.
    Field(CollectionName, String),
    /// A quoted alias.
    Alias(String),
}

/// A made statement: its text, its values (`?1` first), the tables that its fragments read and the collections that
/// they read (each `read.table` collection and each collection that its rules read).
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    /// The SQL text, with numbered parameters `?N`.
    pub text: String,
    /// The bound values, `?1` first.
    pub values: Vec<SqlValue>,
    /// The tables that the fragments of the statement read: the only tables that the read layer lets it read.
    pub tables: BTreeSet<String>,
    /// The collections that the fragments read.
    pub collections: BTreeSet<CollectionName>,
}

/// The state of ONE read as a user: its connection, the schema, the package of the code and its peers, the values and
/// the fragment cache of the user, and the table names of the connection (read once, in the snapshot of the read).
pub(crate) struct ReadContext<'c> {
    conn: &'c Connection,
    schema: Arc<Schema>,
    scope: SqlScope,
    read: ReadScope,
    names: Option<TableNames>,
}

impl<'c> ReadContext<'c> {
    /// The context of a new read of `user` on `conn`, for code of the package of `scope`.
    pub(crate) fn new(conn: &'c Connection, schema: Arc<Schema>, scope: SqlScope, user: User) -> ReadContext<'c> {
        ReadContext { conn, schema, scope, read: ReadScope::new(user), names: None }
    }

    /// The names of the tables and views of the connection, in `main` and in `temp`.
    fn names(&mut self) -> Result<&TableNames, DbError> {
        if self.names.is_none() {
            self.names = Some(table_names(self.conn).map_err(|error| DbError::from(&storage(error)))?);
        }
        self.names.as_ref().ok_or_else(|| DbError::from(&QueryError::Internal("the table names are not read".into())))
    }

    /// The check of a collection of a piece: the package can address it (else `collection_not_a_peer`), and it exists
    /// (else `invalid_request`). The peer check comes first, so a package learns nothing of the collections of a package
    /// that is not its peer.
    fn collection(&self, collection: &CollectionName) -> Result<&crate::schema::Collection, DbError> {
        if !self.scope.access.can_address(&self.scope.package, collection.package()) {
            return Err(error(
                "collection_not_a_peer",
                format!("the package {} cannot name the collection {collection}: its package is not a peer", self.scope.package),
            ));
        }
        self.schema.collections.get(collection).ok_or_else(|| invalid(format!("the collection {collection} is unknown")))
    }
}

/// The names of the tables and views of `conn`, in `main` and in `temp`.
fn table_names(conn: &Connection) -> rusqlite::Result<TableNames> {
    let mut names = Vec::new();
    for sql in [
        "SELECT name FROM sqlite_schema WHERE type IN ('table', 'view')",
        "SELECT name FROM sqlite_temp_schema WHERE type IN ('table', 'view')",
    ] {
        let mut statement = conn.prepare(sql)?;
        let found = statement.query_map([], |row| row.get::<_, String>(0))?;
        for name in found {
            names.push(name?);
        }
    }
    Ok(TableNames::new(names))
}

fn error(code: &'static str, message: String) -> DbError {
    DbError { code, message, field: None, reason: None }
}

fn invalid(message: String) -> DbError {
    error("invalid_request", message)
}

/// The error of a refusal of the scan; `texts` maps the index of a text piece to its index in the piece list.
fn scan_error(mut refusal: ScanRefusal, texts: &[usize]) -> DbError {
    refusal.piece = texts.get(refusal.piece).copied().unwrap_or(refusal.piece);
    DbError { code: refusal.why.code(), message: refusal.to_string(), field: None, reason: refusal.why.reason().map(str::to_string) }
}

/// True when `alias` matches `[A-Za-z_][A-Za-z0-9_]{0,63}`.
fn alias_shape(alias: &str) -> bool {
    let mut bytes = alias.bytes();
    let first = bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_');
    first && alias.len() <= 1 + MAX_ALIAS_TAIL && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Makes the statement of `pieces` with `values` for the read of `ctx` (see the module doc). The fragments' grant reads
/// and folded `exists` reads run on the connection of `ctx`, before any layer of the read is on.
///
/// # Errors
///
/// `invalid_request` for text pieces longer than [`MAX_READ_TEXT_BYTES`] together, a refusal of the scan (the message
/// names the word, the index of the piece and the byte position), a value index with no value, an unknown collection or
/// field, and a bad alias or an alias that is a table or view name; `forbidden_sql` with reason `read_only` for a write
/// word of the scan; `collection_not_a_peer`; `storage` for a failed read of the table names or of a grant (the
/// statement never runs without its rule).
pub(crate) fn assemble(pieces: &[Piece], values: &[SqlValue], ctx: &mut ReadContext<'_>) -> Result<Statement, DbError> {
    ctx.read.next_statement();
    let mut texts = Vec::new();
    let mut indexes = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        if let Piece::Text(text) = piece {
            texts.push(text.as_str());
            indexes.push(index);
        }
    }
    let length = texts.iter().map(|text| text.len()).fold(0_usize, usize::saturating_add);
    if length > MAX_READ_TEXT_BYTES {
        return Err(invalid(format!("the text of the statement is longer than {MAX_READ_TEXT_BYTES} bytes")));
    }
    scan_pieces(&texts, ctx.names()?).map_err(|refusal| scan_error(refusal, &indexes))?;
    let mut text = String::with_capacity(length + 64);
    let mut tables = BTreeSet::new();
    let mut collections = BTreeSet::new();
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Text(part) => text.push_str(part),
            Piece::Value(at) => {
                let value =
                    values.get(*at).ok_or_else(|| invalid(format!("piece {index} names the value {at}, which the call does not give")))?;
                let number = ctx.read.number(value.clone());
                let _ = write!(text, " ?{number} ");
            }
            Piece::Table(collection) => {
                ctx.collection(collection)?;
                let made = fragment(ctx.conn, &ctx.schema, collection, &mut ctx.read).map_err(|error| DbError::from(&error))?;
                text.push(' ');
                text.push_str(&made.sql);
                text.push(' ');
                tables.extend(made.tables);
                collections.extend(made.collections);
            }
            Piece::Field(collection, field) => {
                if !ctx.collection(collection)?.fields.contains_key(field) {
                    return Err(invalid(format!("the collection {collection} has no field \"{field}\"")));
                }
                // A field name of the schema, validated: safe as a quoted identifier.
                let _ = write!(text, " \"{field}\" ");
            }
            Piece::Alias(alias) => {
                if !alias_shape(alias) {
                    return Err(invalid(format!("the alias of piece {index} must match [A-Za-z_][A-Za-z0-9_]{{0,63}}")));
                }
                if ctx.names()?.contains(alias) {
                    return Err(invalid(format!("the alias \"{alias}\" is the name of a table or view")));
                }
                // Checked against its pattern: safe as a quoted identifier.
                let _ = write!(text, " \"{alias}\" ");
            }
        }
    }
    Ok(Statement { text, values: ctx.read.values().to_vec(), tables, collections })
}

/// What the read layer saw while a statement was prepared.
#[derive(Default)]
struct ReadSeen {
    /// The number of actions.
    actions: usize,
    /// The first refused action, as the message of `forbidden_sql`.
    denied: Option<String>,
    /// The statement holds a write action (insert, update, delete).
    write: bool,
}

/// The allow-list of the read layer. `tables`: the tables of the fragments of the statement, in lower-case ASCII.
fn judge_read(context: &AuthContext<'_>, tables: &BTreeSet<String>) -> Result<(), String> {
    match context.action {
        AuthAction::Select | AuthAction::Recursive => Ok(()),
        AuthAction::Read { table_name, .. } => {
            let lower = table_name.to_ascii_lowercase();
            let json = lower == "json_each" || lower == "json_tree";
            if context.database_name == Some("main") && (json || tables.contains(&lower)) {
                Ok(())
            } else {
                Err(format!("a read as a user cannot read \"{table_name}\": a statement reads a table only through read.table"))
            }
        }
        AuthAction::Function { function_name } => {
            if ALLOWED_SQL_FUNCTIONS.iter().any(|allowed| allowed.eq_ignore_ascii_case(function_name)) {
                Ok(())
            } else {
                Err(format!("a read as a user cannot call the function \"{function_name}\""))
            }
        }
        AuthAction::Insert { table_name } | AuthAction::Update { table_name, .. } | AuthAction::Delete { table_name } => {
            Err(format!("a read as a user cannot write the table \"{table_name}\": a read runs read statements only"))
        }
        _ => Err("a read as a user cannot do an action that is not on the allow-list of the read layer".into()),
    }
}

/// The read layer of the authorizer chain over `seen`, for a statement whose fragments read `tables`.
fn read_layer(seen: &Arc<Mutex<ReadSeen>>, tables: &BTreeSet<String>) -> authorizer::Layer {
    let sink = seen.clone();
    let tables: BTreeSet<String> = tables.iter().map(|table| table.to_ascii_lowercase()).collect();
    Box::new(move |context: &AuthContext<'_>| {
        let mut seen = sink.lock().unwrap_or_else(PoisonError::into_inner);
        seen.actions += 1;
        if matches!(context.action, AuthAction::Insert { .. } | AuthAction::Update { .. } | AuthAction::Delete { .. }) {
            seen.write = true;
        }
        judge_read(context, &tables).inspect_err(|message| {
            seen.denied.get_or_insert_with(|| message.clone());
        })
    })
}

/// The limits of SQLite while a read statement is prepared and runs. The other limits stay at their defaults, as for raw
/// SQL (`raw_sql::raw_limits`).
fn read_limits() -> [(SqlLimit, i32); 4] {
    let bytes = |count: usize| i32::try_from(count).unwrap_or(i32::MAX);
    [
        (SqlLimit::SQLITE_LIMIT_LENGTH, bytes(MAX_SQL_RESULT_BYTES)),
        (SqlLimit::SQLITE_LIMIT_SQL_LENGTH, bytes(MAX_READ_STATEMENT_BYTES)),
        (SqlLimit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, MAX_LIKE_PATTERN_BYTES),
        (SqlLimit::SQLITE_LIMIT_VARIABLE_NUMBER, bytes(MAX_READ_VALUES)),
    ]
}

/// The refusal of a write: `forbidden_sql` with reason `read_only`.
fn read_only(message: String) -> RawFailure {
    RawFailure::Refused(DbError { code: "forbidden_sql", message, field: None, reason: Some("read_only".to_string()) })
}

/// The third lock against a write: the prepared statement must be read-only (`sqlite3_stmt_readonly`).
///
/// # Errors
///
/// `forbidden_sql` with reason `read_only` for a statement that is not read-only.
fn require_read_only(statement: &rusqlite::Statement<'_>) -> Result<(), RawFailure> {
    if statement.readonly() {
        Ok(())
    } else {
        Err(read_only("a read as a user runs read statements only: the statement is not read-only".into()))
    }
}

/// A read statement that the read layer passed, with its values bound. The statement is dropped (finalized) before the
/// fence.
pub(crate) struct ReadStatement<'c> {
    statement: rusqlite::Statement<'c>,
    limit: Limit,
    /// The flag of the read that a stop round of the writer sets (spec section 8.10).
    stopped: Arc<AtomicBool>,
    _fence: Fence<'c>,
}

/// Prepares `statement` on `conn` under the read layer, the progress handler (it stops the statement at `end` on the
/// clock of `timer`) and the limits of `read_limits`, and binds its values. Its fragments were made before, on the same
/// connection (`assemble`).
///
/// # Errors
///
/// `forbidden_sql` for more than [`MAX_READ_VALUES`] values, a made statement longer than [`MAX_READ_STATEMENT_BYTES`],
/// a NUL byte, `VACUUM`, a refused action (reason `read_only` for a write), a statement that is not read-only (reason
/// `read_only`), a text that is not exactly one statement, and values that do not fit the markers; `server_busy` for a
/// read that a stop round stopped; the errors of `raw_sql::prepare_error`.
pub(crate) fn prepare_read<'c>(
    conn: &'c Connection,
    statement: &Statement,
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    stopped: &Arc<AtomicBool>,
) -> Result<ReadStatement<'c>, RawFailure> {
    if statement.values.len() > MAX_READ_VALUES {
        return Err(forbidden(format!("the statement has more than {MAX_READ_VALUES} values")));
    }
    check_text(&statement.text, "a read as a user")?;
    let seen = Arc::new(Mutex::new(ReadSeen::default()));
    let fence = Fence::install(conn, end.at, timer.clone(), read_layer(&seen, &statement.tables), &read_limits())?;
    let mut batch = Batch::new(conn, &statement.text);
    let first = rusqlite::fallible_iterator::FallibleIterator::next(&mut batch);
    let (actions, denied, write) = {
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
        (seen.actions, seen.denied.clone(), seen.write)
    };
    if let Some(message) = denied {
        return Err(if write { read_only(message) } else { forbidden(message) });
    }
    let mut prepared = first_statement(first, Some(stopped), end.limit, MAX_READ_STATEMENT_BYTES)?;
    one_statement(&mut batch, actions)?;
    require_read_only(&prepared)?;
    let count = prepared.parameter_count();
    if count != statement.values.len() {
        return Err(forbidden(format!("the statement has {count} markers and {} values", statement.values.len())));
    }
    for (index, value) in statement.values.iter().enumerate() {
        prepared
            .raw_bind_parameter(index + 1, value)
            .map_err(|error| refused("storage", format!("a value cannot be bound: {error}"), None))?;
    }
    Ok(ReadStatement { statement: prepared, limit: end.limit, stopped: stopped.clone(), _fence: fence })
}

/// Runs `statement` to its end and returns its rows, each an object keyed by column name with the values of `db.sql`.
/// There is no row count; the answer is at most `cap` bytes, counted before each value is copied.
///
/// # Errors
///
/// `invalid_row` for a value that a JS caller cannot get, or two columns of one name; `too_many_rows` above `cap` bytes
/// (the message names `read.stream`); `server_busy` for a read that a stop round stopped; the errors of
/// `raw_sql::step_error`.
pub(crate) fn run_all(statement: ReadStatement<'_>, cap: usize) -> Result<Vec<SqlRow>, RawFailure> {
    let ReadStatement { mut statement, limit, stopped, _fence } = statement;
    let names: Vec<String> = statement.column_names().into_iter().map(str::to_string).collect();
    let mut unique = BTreeSet::new();
    if let Some(twice) = names.iter().find(|name| !unique.insert(name.as_str())) {
        return Err(refused("invalid_row", format!("two columns have the name \"{twice}\": give each its own name"), Some(twice.clone())));
    }
    let mut rows = statement.raw_query();
    let mut out = Vec::new();
    let mut bytes = 0_usize;
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(error) => return Err(stopped_read(Some(&stopped), &error).unwrap_or_else(|| step_error(error, limit))),
        };
        let mut object = SqlRow::new();
        for (index, name) in names.iter().enumerate() {
            let value = row.get_ref(index).map_err(|error| RawFailure::Fatal(crate::database::write_storage(error)))?;
            bytes = bytes.saturating_add(name.len() + 4 + value_size(value));
            if bytes > cap {
                return Err(refused(
                    "too_many_rows",
                    format!("the answer of read.all is larger than {cap} bytes: read a large result with read.stream"),
                    None,
                ));
            }
            object.insert(name.clone(), json_value(name, value)?);
        }
        out.push(object);
    }
    Ok(out)
}

/// The rows of `EXPLAIN QUERY PLAN` of `statement` (`id`, `parent`, `detail`), prepared under the read layer as
/// `prepare_read` prepares the statement. The statement itself does not run.
///
/// # Errors
///
/// As [`prepare_read`] and [`run_all`].
pub(crate) fn explain(
    conn: &Connection,
    statement: &Statement,
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    stopped: &Arc<AtomicBool>,
) -> Result<Vec<SqlRow>, RawFailure> {
    // The checks of the text itself first: the prefix would hide its first keyword.
    check_text(&statement.text, "a read as a user")?;
    let plan = Statement { text: format!("EXPLAIN QUERY PLAN {}", statement.text), ..statement.clone() };
    let rows = run_all(prepare_read(conn, &plan, end, timer, stopped)?, MAX_SQL_RESULT_BYTES)?;
    Ok(rows
        .into_iter()
        .map(|row| row.into_iter().filter(|(name, _)| matches!(name.as_str(), "id" | "parent" | "detail")).collect())
        .collect())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::database::SystemTimer;

    fn far() -> Deadline {
        Deadline::after(&SystemTimer, Duration::from_secs(3600), Limit::DbTransaction)
    }

    fn timer() -> Arc<dyn HookTimer> {
        Arc::new(SystemTimer)
    }

    fn statement(text: &str) -> Statement {
        Statement { text: text.into(), values: vec![], tables: BTreeSet::new(), collections: BTreeSet::new() }
    }

    /// `VACUUM` passes the read layer (`VACUUM INTO lower(…)` shows only an allowed function), so the read refuses it by
    /// its keyword.
    #[test]
    fn vacuum_is_refused_by_its_keyword() {
        let conn = crate::connection::open_in_memory().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let failure = prepare_read(&conn, &statement("VACUUM INTO lower('unused')"), far(), &timer(), &stopped).map(|_| ()).unwrap_err();
        let RawFailure::Refused(DbError { code, message, .. }) = &failure else { panic!("{failure:?}") };
        assert_eq!(*code, "forbidden_sql");
        assert!(message.contains("cannot run VACUUM"), "{message}");
    }

    /// A statement that is not read-only is refused with reason `read_only`, after the layer and the keyword check.
    #[test]
    fn a_statement_that_is_not_read_only_is_refused() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (a)").unwrap();
        assert!(require_read_only(&conn.prepare("SELECT a FROM t").unwrap()).is_ok());
        let failure = require_read_only(&conn.prepare("INSERT INTO t VALUES (1)").unwrap()).unwrap_err();
        let RawFailure::Refused(DbError { code, reason, .. }) = &failure else { panic!("{failure:?}") };
        assert_eq!((*code, reason.as_deref()), ("forbidden_sql", Some("read_only")));
    }

    /// The scan and the alias check know the tables and views of `main` and of `temp` (ruling 3).
    #[test]
    fn the_table_names_hold_main_and_temp() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (a); CREATE VIEW v AS SELECT 1; CREATE TEMP TABLE tt (a); CREATE TEMP VIEW tv AS SELECT 1;")
            .unwrap();
        let names = table_names(&conn).unwrap();
        for name in ["t", "v", "tt", "TV"] {
            assert!(names.contains(name), "{name}");
        }
        assert!(!names.contains("other"));
    }

    #[test]
    fn an_alias_has_its_shape() {
        for good in ["a", "_", "l", "A_1", &format!("a{}", "b".repeat(63))] {
            assert!(alias_shape(good), "{good}");
        }
        for bad in ["", "1a", "a-b", "a b", "\"a\"", "é", &format!("a{}", "b".repeat(64))] {
            assert!(!alias_shape(bad), "{bad}");
        }
    }
}
