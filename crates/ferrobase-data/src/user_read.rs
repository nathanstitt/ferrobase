//! A read with SQL as a user (`ctx.db.read`, design sections 3, 5 and 6 of plan user-sql-read): the assembly of one
//! statement from its pieces, and its prepare under the read layer of the authorizer.
//!
//! Server code sends pieces, not text: text, bound values, the fragment of a collection (`read.table`), a checked field
//! (`read.field`) and a checked alias (`read.alias`). [`assemble`] makes the statement:
//!
//! 1. A statement has at most [`MAX_READ_PIECES`] pieces, and its text pieces together are at most
//!    [`MAX_READ_TEXT_BYTES`]. Every text piece (also the separator of `read.join`, which comes as text) goes through
//!    `read_scan::scan_pieces`, with the table and view names of the read's connection (`sqlite_schema` and
//!    `sqlite_temp_schema`).
//! 2. A value becomes a numbered parameter `?N`; a collection becomes its fragment (`read_fragment`), with the read
//!    rule and the field rules of the user. The columns of a fragment are `id` and the fields of the collection: a
//!    fragment has no `_version` column. A field and an alias are checked by Rust again (an unknown name is
//!    `invalid_request`, ruling 21), and a collection that the package cannot address is `collection_not_a_peer`. A
//!    field name and an alias get the name check of a word of the scan too: a table or view name, or a name that starts
//!    with `sqlite_` or `_`, is `invalid_request`. So a field whose name is the name of a table cannot be named with
//!    `read.field` (accepted: it would name a raw table that a fragment of the statement holds).
//! 3. Rust puts one space between each two pieces, two text pieces too, so that no word, string, quoted name, blob or
//!    comment spans two pieces (`?3` and `5` would be `?35`; `"a"` and `"b"` one name; `main.books_` and `notes` the
//!    raw table of a fragment of the statement, with no rule).
//! 4. The made text is at most [`MAX_READ_STATEMENT_BYTES`]: the assembly stops as soon as it passes it.
//!
//! The barrier. A statement can raise an error when its text can (`read_scan::ScanFacts::can_raise`), when a
//! `read.field` or a `read.alias` has the name of a function that can, or when a bound text is long. Then each fragment
//! with a rule has a barrier (`read_fragment`), so no expression of the statement runs on a hidden row. The filter of
//! `read.table` ([`Piece::TableWhere`]) is inside the barrier, so it uses the index of the table. It names only fields
//! with no field read rule, and its values are bound.
//!
//! The error of a statement that SQLite cannot prepare or run holds SQLite's message only, never the made text: the text
//! holds the rules of the fragments and the facts of the user that they fold, and server code can forward an error.
//! `EXPLAIN` (in `read.all`) and `read.explain` show the structure of the fragments (their tables, indexes and
//! subqueries). That is accepted: the code that asks has full authority over its own package and its peers, and the
//! plan holds no row value.
//!
//! The grant reads and the folded `exists` reads of the fragments run on the read's own connection, inside its
//! transaction (the snapshot of the read), before the read layer is on.
//!
//! [`prepare_read`] prepares the statement under the read layer of the authorizer chain, the progress handler and the
//! limits of `read_limits`. The read layer is an allow-list: `SELECT`, `RECURSIVE`, a `READ` of a table that a fragment
//! of the statement holds (in `main`) or of the table-valued `json_each` and `json_tree`, a `READ` with no column of a
//! name that is not a table or view of the schema and does not start with `sqlite_` (below), and a `FUNCTION` on
//! [`ALLOWED_SQL_FUNCTIONS`]. The read layer refuses every other action: a write (`forbidden_sql` with reason
//! `read_only`), each `PRAGMA` (also a read of a column of `pragma_*` and `dbstat`), `ATTACH`, `DETACH`, each schema
//! change, the statements of a transaction and a savepoint, and each other function. After the prepare the statement
//! must be read-only (`sqlite3_stmt_readonly`) and the text exactly one statement; `VACUUM` is refused by its keyword
//! (SQLite asks the authorizer nothing about it). A write is refused three times: by the write pass of the scan, by the
//! read layer and by the read-only check. The layers of the connection (the guard of the auth tables) also judge each
//! action.
//!
//! A `READ` with no column. For a FROM item whose columns are not used (`SELECT count(*) FROM c`), SQLite asks for a
//! `READ` of the item's name with the column `""` and no database (`main` when the name has it). A CTE, an unqualified
//! table and an unqualified eponymous virtual table (`dbstat`, a `pragma_` table) all give that same callback, so the
//! layer cannot tell them apart. The layer allows it when the name is not a table or view of `main` or `temp` and does
//! not start with `sqlite_` (the schema tables of SQLite, `sqlite_master` and its kin, are not rows of
//! `sqlite_schema`); a table or view of the schema still needs a fragment of the statement. The scan is the guard of
//! the rest: its names (`table_names`, read on the read's connection before the layer is on) hold the tables and views
//! and every virtual table module of `PRAGMA module_list` but `json_each` and `json_tree`, and it refuses each name that
//! starts with `pragma_` or `sqlite_` (also as a whole string), so no word, quoted name or whole string of the text can
//! name `dbstat`, a `pragma_` table, an fts or an rtree table, or a schema table of SQLite. That is safe: a name that
//! reaches the layer this way is a CTE of the statement (its rows come from the statement, so from fragments) or
//! `json_each` or `json_tree` over a bound value. A `READ` of a column of a virtual table, or of a table that no
//! fragment holds, is refused as before.
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

use rusqlite::{
    Batch, Connection, ErrorCode,
    hooks::{AuthAction, AuthContext},
    limits::Limit as SqlLimit,
    types::ValueRef,
};

use crate::{
    authorizer,
    database::{Deadline, HookTimer, QueryError, ReadRegistry, ReaderLease, storage, write_storage},
    expr::Expr,
    names::CollectionName,
    raw_sql::{
        ALLOWED_SQL_FUNCTIONS, Fence, MAX_SQL_RESULT_BYTES, RawFailure, SqlRow, SqlScope, SqlValue, check_text, first_statement, forbidden,
        json_value, message_detail, one_statement, refused, step_error, stopped_read,
    },
    read_fragment::{ReadScope, fragment, fragment_where},
    read_scan::{ScanRefusal, TableNames, name_check, names_raising_function, scan_pieces},
    scalar::{Scalar, User},
    schema::{Collection, Schema},
    session::{DbError, Limit, OpKind},
};

/// The most bytes of the text pieces of one statement, together (before the fragments are put in).
pub const MAX_READ_TEXT_BYTES: usize = 512 * 1024;

/// The most bytes of a made statement (`SQLITE_LIMIT_SQL_LENGTH`).
pub const MAX_READ_STATEMENT_BYTES: usize = 2 * 1_048_576;

/// The most pieces of one statement (a ruling of the controller: the design gives no count). With the limit of the made
/// text, it bounds the work of an assembly before any SQLite limit is reached.
pub const MAX_READ_PIECES: usize = 65_536;

/// The most bound values of one statement, the values of the fragments included (`SQLITE_LIMIT_VARIABLE_NUMBER`).
pub const MAX_READ_VALUES: usize = 32_766;

/// The most bytes of the pattern of `LIKE` and `GLOB`, as in raw SQL: the match of a pattern with many `%` costs time
/// inside one call, where the progress handler does not run.
const MAX_LIKE_PATTERN_BYTES: i32 = 1000;

/// The most characters of an alias after its first.
const MAX_ALIAS_TAIL: usize = 63;

/// One piece of a read statement, as the JS half sends it.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// SQL text of server code; it goes through the scan.
    Text(String),
    /// The value at this index of the values of the statement: a numbered parameter.
    Value(usize),
    /// The fragment of a collection: the rows and the values that the user may read.
    Table(CollectionName),
    /// The fragment of a collection, with a filter on its own fields.
    TableWhere(CollectionName, Expr),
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
    names: Option<Arc<TableNames>>,
}

impl<'c> ReadContext<'c> {
    /// The context of a new read of `user` on `conn`, for code of the package of `scope`.
    pub(crate) fn new(conn: &'c Connection, schema: Arc<Schema>, scope: SqlScope, user: User) -> ReadContext<'c> {
        ReadContext { conn, schema, scope, read: ReadScope::new(user), names: None }
    }

    /// The names of the tables and views of the connection, in `main` and in `temp`, and its virtual table modules
    /// (`table_names`), read once for the read.
    pub(crate) fn names(&mut self) -> Result<Arc<TableNames>, DbError> {
        if self.names.is_none() {
            self.names = Some(Arc::new(table_names(self.conn).map_err(|error| DbError::from(&storage(error)))?));
        }
        self.names.clone().ok_or_else(|| DbError::from(&QueryError::Internal("the table names are not read".into())))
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

/// The names of the tables and views of `conn`, in `main` and in `temp`, and its virtual table modules (`PRAGMA
/// module_list`). Read outside the read layer, which refuses each pragma.
pub(crate) fn table_names(conn: &Connection) -> rusqlite::Result<TableNames> {
    let strings = |sql: &str| -> rusqlite::Result<Vec<String>> {
        let mut statement = conn.prepare(sql)?;
        let found = statement.query_map([], |row| row.get::<_, String>(0))?;
        found.collect()
    };
    let mut names = strings("SELECT name FROM sqlite_schema WHERE type IN ('table', 'view')")?;
    names.extend(strings("SELECT name FROM sqlite_temp_schema WHERE type IN ('table', 'view')")?);
    Ok(TableNames::new(names).with_modules(strings("SELECT name FROM pragma_module_list")?))
}

fn error(code: &'static str, message: String) -> DbError {
    DbError { code, message, field: None, reason: None }
}

fn invalid(message: String) -> DbError {
    error("invalid_request", message)
}

/// The most bytes of a bound text of a statement with no barrier. SQLite builds a record of the values of an `IN` list
/// only when the term runs, so a longer value can pass the length limit for one row and not for another.
const MAX_QUIET_VALUE_BYTES: usize = 64 * 1024;

/// True for a piece that can raise and that the scan of the text pieces does not see: a long bound text, and a quoted
/// name of the assembly (`read.field`, `read.alias`) that is the name of a function that can raise (with a `(` after
/// it, it calls that function).
fn raises(piece: &Piece, values: &[SqlValue]) -> bool {
    match piece {
        Piece::Value(at) => matches!(values.get(*at), Some(SqlValue::Text(text)) if text.len() > MAX_QUIET_VALUE_BYTES),
        Piece::Field(_, name) | Piece::Alias(name) => names_raising_function(name),
        Piece::Text(_) | Piece::Table(_) | Piece::TableWhere(..) => false,
    }
}

/// True when a text literal of `filter` is longer than [`MAX_QUIET_VALUE_BYTES`].
fn holds_long_text(filter: &Expr) -> bool {
    let long = |value: &Scalar| matches!(value, Scalar::Text(text) if text.len() > MAX_QUIET_VALUE_BYTES);
    match filter {
        Expr::Value(value) => long(value),
        Expr::In(of, values) => holds_long_text(of) || values.iter().any(long),
        Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
            holds_long_text(a) || holds_long_text(b)
        }
        Expr::Not(a) | Expr::IsNull(a) => holds_long_text(a),
        Expr::And(items) | Expr::Or(items) => items.iter().any(holds_long_text),
        Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Masked { .. } => false,
    }
}

/// Checks the filter of `read.table`, which runs inside the barrier: fields of the collection (no `json` field), no
/// user value, no field with a field read rule (the number of rows would tell its hidden value), and no long text (it
/// is a value of the statement inside the barrier, with the bound of [`MAX_QUIET_VALUE_BYTES`]).
fn check_seek(collection: &Collection, seek: &Expr) -> Result<(), String> {
    seek.check(&collection.fields, false).map_err(|error| format!("is not valid: {error}"))?;
    if holds_long_text(seek) {
        return Err(format!("holds a text that is longer than {MAX_QUIET_VALUE_BYTES} bytes"));
    }
    match seek.row_fields().into_iter().find(|name| collection.fields.get(*name).is_some_and(|field| field.read.is_some())) {
        Some(name) => Err(format!("names the field \"{name}\", which has a read rule")),
        None => Ok(()),
    }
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
    if pieces.len() > MAX_READ_PIECES {
        return Err(invalid(format!("the statement has more than {MAX_READ_PIECES} pieces")));
    }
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
    let names = ctx.names()?;
    let facts = scan_pieces(&texts, &names).map_err(|refusal| scan_error(refusal, &indexes))?;
    ctx.read.next_statement(facts.can_raise || pieces.iter().any(|piece| raises(piece, values)));
    let mut text = String::with_capacity(length + 64);
    let mut tables = BTreeSet::new();
    let mut collections = BTreeSet::new();
    for (index, piece) in pieces.iter().enumerate() {
        // One space between each two pieces, two text pieces too: no token spans two pieces.
        if index > 0 {
            text.push(' ');
        }
        match piece {
            Piece::Text(part) => text.push_str(part),
            Piece::Value(at) => {
                let value =
                    values.get(*at).ok_or_else(|| invalid(format!("piece {index} names the value {at}, which the call does not give")))?;
                let number = ctx.read.number(value.clone());
                let _ = write!(text, "?{number}");
            }
            Piece::Table(collection) | Piece::TableWhere(collection, _) => {
                let own = ctx.collection(collection)?;
                let made = match piece {
                    Piece::TableWhere(_, seek) => {
                        check_seek(own, seek).map_err(|why| invalid(format!("the filter of read.table of {collection} {why}")))?;
                        fragment_where(ctx.conn, &ctx.schema, collection, seek, &mut ctx.read)
                    }
                    _ => fragment(ctx.conn, &ctx.schema, collection, &mut ctx.read),
                }
                .map_err(|error| fragment_error(collection, &error))?;
                text.push_str(&made.sql);
                tables.extend(made.tables);
                collections.extend(made.collections);
            }
            Piece::Field(collection, field) => {
                if !ctx.collection(collection)?.fields.contains_key(field) {
                    return Err(invalid(format!("the collection {collection} has no field \"{field}\"")));
                }
                if name_check(field, &names).is_some() {
                    return Err(invalid(format!(
                        "the field \"{field}\" of {collection} has the name of a table or an internal name: read.field cannot name it"
                    )));
                }
                // A field name of the schema, validated: safe as a quoted identifier.
                let _ = write!(text, "\"{field}\"");
            }
            Piece::Alias(alias) => {
                if !alias_shape(alias) {
                    return Err(invalid(format!("the alias of piece {index} must match [A-Za-z_][A-Za-z0-9_]{{0,63}}")));
                }
                if name_check(alias, &names).is_some() {
                    return Err(invalid(format!("the alias \"{alias}\" is the name of a table or view, or starts with sqlite_ or _")));
                }
                // Checked against its pattern: safe as a quoted identifier.
                let _ = write!(text, "\"{alias}\"");
            }
        }
        // Stopped as soon as it passes the limit: a piece list cannot make the server build a text of any size.
        if text.len() > MAX_READ_STATEMENT_BYTES {
            return Err(error("forbidden_sql", format!("the statement is longer than {MAX_READ_STATEMENT_BYTES} bytes while it is made")));
        }
    }
    Ok(Statement { text, values: ctx.read.values().to_vec(), tables, collections })
}

/// The error of a fragment that cannot be made. A `storage` cause can hold the SQL of a grant read (the rule): it goes to
/// the log of the server, and server code gets a message with no SQL.
fn fragment_error(collection: &CollectionName, failure: &QueryError) -> DbError {
    match failure {
        QueryError::Storage(cause) => {
            tracing::error!(event = "read_fragment_failed", collection = %collection, cause = %cause, "the fragment of a read cannot be made");
            error("storage", format!("the rule of the collection {collection} cannot be read: the cause is in the log of the server"))
        }
        other => DbError::from(other),
    }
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

/// The allow-list of the read layer. `tables`: the tables of the fragments of the statement, in lower-case ASCII;
/// `names`: the tables and views of the schema (and the modules) of the connection.
fn judge_read(context: &AuthContext<'_>, tables: &BTreeSet<String>, names: &TableNames) -> Result<(), String> {
    match context.action {
        AuthAction::Select | AuthAction::Recursive => Ok(()),
        AuthAction::Read { table_name, column_name } => {
            let lower = table_name.to_ascii_lowercase();
            let json = lower == "json_each" || lower == "json_tree";
            let main = context.database_name == Some("main");
            // A FROM item whose columns are not used (`count(*)`): SQLite asks for a READ of its name with no column. A
            // CTE, an unqualified eponymous virtual table and an unqualified table all look alike here, so the scan is
            // the guard (it refuses each table, view and module name in the text); a table of the schema still needs a
            // fragment of the statement.
            // The schema tables of SQLite (`sqlite_master`, `sqlite_schema`, …) are not rows of `sqlite_schema`: a name
            // that starts with `sqlite_` is never one of these.
            let unused = column_name.is_empty()
                && (main || context.database_name.is_none())
                && !names.in_schema(&lower)
                && !lower.starts_with("sqlite_");
            if (main && (json || tables.contains(&lower))) || unused {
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

/// The read layer of the authorizer chain over `seen`, for a statement whose fragments read `tables`, on a connection
/// whose tables, views and modules are `names`.
fn read_layer(seen: &Arc<Mutex<ReadSeen>>, allowed: &Allowed) -> authorizer::Layer {
    let sink = seen.clone();
    let Allowed { tables, names } = allowed.clone();
    Box::new(move |context: &AuthContext<'_>| {
        let mut seen = sink.lock().unwrap_or_else(PoisonError::into_inner);
        seen.actions += 1;
        if matches!(context.action, AuthAction::Insert { .. } | AuthAction::Update { .. } | AuthAction::Delete { .. }) {
            seen.write = true;
        }
        judge_read(context, &tables, &names).inspect_err(|message| {
            seen.denied.get_or_insert_with(|| message.clone());
        })
    })
}

/// The limits of SQLite for the life of a read (ruling 5: the reader is the read's alone). The other limits stay at
/// their defaults, as for raw SQL (`raw_sql::raw_limits`).
///
/// `cap`, the most bytes of the answer of `all` (ruling 17), is counted on the rows of the answer and is not SQLite's
/// length limit: a limit below a stored value would raise when a comparison loads it, also on a row that the read rule
/// hides. So the length limit is never below the store limit of one value, and that bounds each value that a statement
/// builds (`zeroblob`, `printf`, `replace`).
fn read_limits(cap: usize) -> [(SqlLimit, i32); 4] {
    let bytes = |count: usize| i32::try_from(count).unwrap_or(i32::MAX);
    [
        (SqlLimit::SQLITE_LIMIT_LENGTH, bytes(cap.max(crate::connection::MAX_STORED_VALUE_BYTES))),
        (SqlLimit::SQLITE_LIMIT_SQL_LENGTH, bytes(MAX_READ_STATEMENT_BYTES)),
        (SqlLimit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, MAX_LIKE_PATTERN_BYTES),
        (SqlLimit::SQLITE_LIMIT_VARIABLE_NUMBER, bytes(MAX_READ_VALUES)),
    ]
}

/// The limits of `read_limits` on a connection while it lives; the drop puts each limit back (also on a panic), before
/// the reader goes back to the pool.
pub(crate) struct ReadLimits<'c> {
    conn: &'c Connection,
    before: Vec<(SqlLimit, i32)>,
}

impl<'c> ReadLimits<'c> {
    /// Sets the limits of a read with the cap `cap` on `conn`.
    ///
    /// # Errors
    ///
    /// `storage` when SQLite refuses a limit (it does not for a valid category); the limits set before it are put back.
    pub(crate) fn install(conn: &'c Connection, cap: usize) -> Result<ReadLimits<'c>, DbError> {
        let mut limits = ReadLimits { conn, before: Vec::new() };
        for (limit, value) in read_limits(cap) {
            let before = conn.set_limit(limit, value).map_err(|error| DbError::from(&storage(error)))?;
            limits.before.push((limit, before));
        }
        Ok(limits)
    }
}

impl Drop for ReadLimits<'_> {
    fn drop(&mut self) {
        for (limit, before) in self.before.drain(..).rev() {
            // SQLite refuses no value that it gave back for a valid category; a failure leaves nothing to do here.
            let _ = self.conn.set_limit(limit, before);
        }
    }
}

/// The flags of a read that other threads set: `stopped` by a stop round of the writer (spec section 8.10) or by
/// `shutdown`, `cancelled` by a cancel of server code that interrupted a statement.
#[derive(Clone, Default)]
pub(crate) struct Watch {
    pub(crate) stopped: Arc<AtomicBool>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

impl Watch {
    /// The flags that stop a statement in the progress handler: a stop round or a cancel that comes before the first
    /// step of a statement (SQLite clears that interrupt at the step) still stops it.
    fn flags(&self) -> Vec<Arc<AtomicBool>> {
        vec![self.stopped.clone(), self.cancelled.clone()]
    }

    /// The failure of an interrupt that a stop round (`server_busy`) or a cancel (`aborted`) caused; `None` for any other
    /// failure, also for the stop of the progress handler (its time limit).
    fn interrupted(&self, error: &rusqlite::Error) -> Option<RawFailure> {
        if error.sqlite_error_code() != Some(ErrorCode::OperationInterrupted) {
            return None;
        }
        if let Some(stopped) = stopped_read(Some(&self.stopped), error) {
            return Some(stopped);
        }
        self.cancelled.load(Ordering::SeqCst).then(|| RawFailure::Refused(aborted()))
    }
}

/// The section of the work of a statement (ruling 5): the read layer of the authorizer over `tables` and the progress
/// handler, which stops the work at `end` and when a flag of `watch` is set, while it lives. No SQLite limit changes:
/// those are set for the read.
fn read_fence<'c>(
    conn: &'c Connection,
    (end, timer): (Deadline, &Arc<dyn HookTimer>),
    allowed: &Allowed,
    seen: &Arc<Mutex<ReadSeen>>,
    watch: &Watch,
) -> Result<Fence<'c>, RawFailure> {
    Fence::install_watched(conn, (end.at, timer.clone()), read_layer(seen, allowed), &[], watch.flags())
}

/// What the read layer of a statement judges by: the tables of its fragments, and the names of the connection.
#[derive(Clone)]
struct Allowed {
    /// The tables of the fragments, in lower-case ASCII: the only tables of the schema that the statement reads.
    tables: BTreeSet<String>,
    /// The tables, views and modules of the connection (`table_names`).
    names: Arc<TableNames>,
}

impl Allowed {
    fn new(tables: &BTreeSet<String>, names: Arc<TableNames>) -> Allowed {
        Allowed { tables: tables.iter().map(|table| table.to_ascii_lowercase()).collect(), names }
    }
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

/// A read statement that the read layer passed, with its values bound. No layer and no progress handler stay on with
/// it (ruling 5): each batch of its steps installs them again (`read_fence`).
pub(crate) struct ReadStatement<'c> {
    statement: rusqlite::Statement<'c>,
    /// The tables of its fragments and the names of the connection: the layer of each batch judges by them.
    allowed: Allowed,
    watch: Watch,
}

/// Prepares `statement` on `conn` under the read layer and the progress handler (it stops the prepare at `end` on the
/// clock of `timer`), and binds its values. The layer and the handler are off again when it returns (ruling 5); the
/// limits of the read are on the connection already (`ReadLimits`). Its fragments were made before, on the same
/// connection (`assemble`).
///
/// # Errors
///
/// `forbidden_sql` for more than [`MAX_READ_VALUES`] values, a made statement longer than [`MAX_READ_STATEMENT_BYTES`],
/// a NUL byte, `VACUUM`, a refused action (reason `read_only` for a write), a statement that is not read-only (reason
/// `read_only`), a text that is not exactly one statement, and values that do not fit the markers; `server_busy` for a
/// read that a stop round stopped; `aborted` for a prepare that a cancel stopped; the errors of `raw_sql::prepare_error`.
pub(crate) fn prepare_read<'c>(
    conn: &'c Connection,
    (statement, names): (&Statement, &Arc<TableNames>),
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    watch: &Watch,
) -> Result<ReadStatement<'c>, RawFailure> {
    if statement.values.len() > MAX_READ_VALUES {
        return Err(forbidden(format!("the statement has more than {MAX_READ_VALUES} values")));
    }
    check_text(&statement.text, "a read as a user")?;
    let seen = Arc::new(Mutex::new(ReadSeen::default()));
    let allowed = Allowed::new(&statement.tables, names.clone());
    let fence = read_fence(conn, (end, timer), &allowed, &seen, watch)?;
    let mut batch = Batch::new(conn, &statement.text);
    let first = rusqlite::fallible_iterator::FallibleIterator::next(&mut batch);
    let (actions, denied, write) = {
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
        (seen.actions, seen.denied.clone(), seen.write)
    };
    if let Some(message) = denied {
        return Err(if write { read_only(message) } else { forbidden(message) });
    }
    if let Err(error) = &first
        && let Some(failure) = watch.interrupted(error)
    {
        return Err(failure);
    }
    let mut prepared = first_statement(first, Some(&watch.stopped), (end.limit, MAX_READ_STATEMENT_BYTES), message_detail)?;
    one_statement(&mut batch, actions)?;
    drop(fence);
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
    Ok(ReadStatement { statement: prepared, allowed, watch: watch.clone() })
}

/// The column names of `statement`, each once.
///
/// # Errors
///
/// `invalid_row` for two columns of one name.
fn column_names(statement: &rusqlite::Statement<'_>) -> Result<Vec<String>, RawFailure> {
    let names: Vec<String> = statement.column_names().into_iter().map(str::to_string).collect();
    let mut unique = BTreeSet::new();
    if let Some(twice) = names.iter().find(|name| !unique.insert(name.as_str())) {
        return Err(refused("invalid_row", format!("two columns have the name \"{twice}\": give each its own name"), Some(twice.clone())));
    }
    Ok(names)
}

/// The failure of a step of a read: a stop round, a cancel, else `read_step_error`.
fn step_failure(watch: &Watch, error: rusqlite::Error, limit: Limit) -> RawFailure {
    watch.interrupted(&error).unwrap_or_else(|| read_step_error(error, limit))
}

/// Runs `statement` to its end, under the read layer and the progress handler (it stops the steps at `end`), and returns
/// its rows, each an object keyed by column name with the values of `db.sql`. There is no row count; the answer is at
/// most `cap` bytes, counted before each value is copied.
///
/// # Errors
///
/// `invalid_row` for a value that a JS caller cannot get, or two columns of one name; `too_many_rows` above `cap` bytes
/// (the message names `read.stream`); `server_busy` for a read that a stop round stopped; `aborted` for a cancel; the
/// errors of `raw_sql::step_error`.
pub(crate) fn run_all(
    conn: &Connection,
    statement: ReadStatement<'_>,
    cap: usize,
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
) -> Result<Vec<SqlRow>, RawFailure> {
    // Before the statement: the statement is dropped (finalized) first.
    let _fence = read_fence(conn, (end, timer), &statement.allowed, &Arc::default(), &statement.watch)?;
    let ReadStatement { mut statement, watch, .. } = statement;
    let names = column_names(&statement)?;
    let mut rows = statement.raw_query();
    let mut out = Vec::new();
    let mut bytes = 0_usize;
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(error) => return Err(step_failure(&watch, error, end.limit)),
        };
        let mut object = SqlRow::new();
        for (index, name) in names.iter().enumerate() {
            let value = row.get_ref(index).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
            bytes = bytes.saturating_add(member_size(name, value));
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

/// The bytes of a JSON string of `bytes` (UTF-8 text): the quotes, and each byte as `serde_json` writes it (`"` and `\`
/// as two bytes, a control byte as two or six, each other byte as itself).
fn json_text_size(bytes: &[u8]) -> usize {
    bytes.iter().fold(2_usize, |size, byte| {
        size.saturating_add(match byte {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0x00..=0x1f => 6,
            _ => 1,
        })
    })
}

/// The bytes of one member `"name":value,` of a row in the JSON of an answer, read from SQLite's value before any copy:
/// the escaped text of a string, the digits of an integer, at most 24 bytes for a real, 4 for null. A blob is refused
/// later (`json_value`); its bytes count as a string.
fn member_size(name: &str, value: ValueRef<'_>) -> usize {
    let value = match value {
        ValueRef::Null => 4,
        ValueRef::Integer(int) => {
            let digits = int.unsigned_abs().checked_ilog10().map_or(1, |log| usize::try_from(log).map_or(20, |log| log + 1));
            digits + usize::from(int < 0)
        }
        ValueRef::Real(_) => 24,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => json_text_size(bytes),
    };
    json_text_size(name.as_bytes()).saturating_add(2).saturating_add(value)
}

/// The error of a failed step of a read statement: the time limit and SQLite's length limit as for raw SQL
/// (`raw_sql::step_error`, whose messages hold no text of SQLite); any other failure is a fatal `storage` error whose
/// message is SQLite's message only (`raw_sql::message_detail`), never the statement.
fn read_step_error(error: rusqlite::Error, limit: Limit) -> RawFailure {
    match error.sqlite_error_code() {
        // The work budget of a statement of a read session: the session logs it (`Session::finish`).
        Some(ErrorCode::OperationInterrupted) if limit == Limit::ReadStatement => {
            RawFailure::Fatal(crate::database::WriteError::HookTimeout { limit, op: OpKind::Read })
        }
        Some(ErrorCode::OperationInterrupted | ErrorCode::TooBig) => step_error(error, limit),
        _ => RawFailure::Fatal(write_storage(format!("a read statement failed: {}", message_detail(&error)))),
    }
}

/// The rows of `EXPLAIN QUERY PLAN` of `statement` (`id`, `parent`, `detail`), prepared under the read layer as
/// `prepare_read` prepares the statement. The statement itself does not run.
///
/// # Errors
///
/// As [`prepare_read`] and [`run_all`].
pub(crate) fn explain(
    conn: &Connection,
    (statement, names): (&Statement, &Arc<TableNames>),
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    watch: &Watch,
) -> Result<Vec<SqlRow>, RawFailure> {
    // The checks of the text itself first: the prefix would hide its first keyword.
    check_text(&statement.text, "a read as a user")?;
    let plan = Statement { text: format!("EXPLAIN QUERY PLAN {}", statement.text), ..statement.clone() };
    let rows = run_all(conn, prepare_read(conn, (&plan, names), end, timer, watch)?, MAX_SQL_RESULT_BYTES, end, timer)?;
    Ok(rows
        .into_iter()
        .map(|row| row.into_iter().filter(|(name, _)| matches!(name.as_str(), "id" | "parent" | "detail")).collect())
        .collect())
}

/// The options of a read: the longest time that it holds its snapshot, and the most bytes of the answer of `all`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptions {
    /// `holdMs`: 1 ms to `HookLimits::read_hold_max`.
    pub hold: Duration,
    /// The most bytes of the answer of one `all` (the memory limit of the call), and SQLite's length limit of a value.
    pub cap_bytes: usize,
}

/// The most requests of one read that wait in its queue.
pub(crate) const READ_QUEUE: usize = 16;

/// The longest `timeoutMs` of a statement.
pub const MAX_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The most rows of one batch of a stream.
pub const MAX_STREAM_BATCH: usize = 1000;

/// The most bytes of one batch of a stream; one row alone may pass it.
pub const MAX_STREAM_BATCH_BYTES: usize = 1_048_576;

/// The answer channel of one request.
type Reply<T> = tokio::sync::oneshot::Sender<Result<T, DbError>>;

/// A message to the task of a read: a request of the handle, its end, or a stop of the server.
pub(crate) enum ReadMsg {
    /// A request of the handle.
    Ask(Request),
    /// [`UserRead::end`] (with a reply when the reader is back) or the drop of the handle.
    End(Option<tokio::sync::oneshot::Sender<()>>),
    /// A stop round of the WAL ceiling (spec section 8.10).
    Stop,
    /// `Database::shutdown`.
    Shutdown,
}

/// A request of the handle of a read.
pub(crate) enum Request {
    All {
        pieces: Vec<Piece>,
        values: Vec<SqlValue>,
        timeout: Duration,
        reply: Reply<Vec<SqlRow>>,
    },
    Explain {
        pieces: Vec<Piece>,
        values: Vec<SqlValue>,
        reply: Reply<Vec<SqlRow>>,
    },
    Open {
        pieces: Vec<Piece>,
        values: Vec<SqlValue>,
        timeout: Duration,
        reply: Reply<()>,
    },
    Next {
        batch: usize,
        reply: Reply<Option<Vec<SqlRow>>>,
    },
    Close {
        reply: Reply<()>,
    },
    #[cfg(any(test, feature = "test-support"))]
    Busy {
        reply: Reply<bool>,
    },
}

impl Request {
    /// Answers the request with `error`.
    fn refuse(self, error: DbError) {
        // A caller that stopped waiting gets nothing: the send can fail.
        match self {
            Request::All { reply, .. } | Request::Explain { reply, .. } => drop(reply.send(Err(error))),
            Request::Open { reply, .. } | Request::Close { reply } => drop(reply.send(Err(error))),
            Request::Next { reply, .. } => drop(reply.send(Err(error))),
            #[cfg(any(test, feature = "test-support"))]
            Request::Busy { reply } => drop(reply.send(Err(error))),
        }
    }
}

/// Why a read ended.
#[derive(Debug, Clone)]
enum ReadEnd {
    /// [`UserRead::end`] or the drop of the handle.
    Ended,
    /// A stop round of the WAL ceiling.
    Stopped,
    /// `Database::shutdown`.
    Shutdown,
    /// The end of its hold.
    Expired,
    /// The read could not begin.
    Failed(DbError),
}

/// The error of a request after a stop round (`server_busy`).
fn stopped_error() -> DbError {
    DbError::from(&QueryError::Stopped)
}

/// The error of a request after `shutdown` (`server_busy`).
pub(crate) fn shut_down() -> DbError {
    error("server_busy", "the database shut down: the read has ended".into())
}

/// `storage` when the transaction of the read is gone: SQLite rolls a transaction back by itself after some failures of
/// a statement (an I/O error, a full disk, no memory), so the read has no snapshot left and ends; else `None`.
fn lost_snapshot(conn: &Connection) -> Option<DbError> {
    conn.is_autocommit()
        .then(|| DbError::from(&storage("a failure of SQLite rolled the read back: its snapshot is gone, and the read has ended")))
}

/// The error of a request after the end of the hold.
fn expired() -> DbError {
    error("read_expired", "the read held its snapshot for its hold (holdMs): it has ended".into())
}

/// The error of a statement that a cancel stopped.
fn aborted() -> DbError {
    error("aborted", "the statement was cancelled".into())
}

/// The state of a read that its handle, its cancel and its task share.
pub(crate) struct ReadShared {
    registry: ReadRegistry,
    entry: u64,
    /// Set by the task before it drops its queue: a request that finds the queue closed reads it.
    end: Mutex<Option<ReadEnd>>,
    /// Set by the drop of the handle.
    dropped: AtomicBool,
    /// The collections of the statements that ran (`all`, `open`; ruling 28).
    collections: Mutex<BTreeSet<CollectionName>>,
}

impl ReadShared {
    /// The error of a request after the end of the read.
    fn ended_error(&self) -> DbError {
        match &*self.end.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(ReadEnd::Stopped) => stopped_error(),
            Some(ReadEnd::Shutdown) => shut_down(),
            Some(ReadEnd::Expired) => expired(),
            Some(ReadEnd::Failed(error)) => error.clone(),
            Some(ReadEnd::Ended) | None => invalid("the read has ended".into()),
        }
    }
}

/// The cancel of the statement of a read that works now (`signal` of server code). A cancel when no statement works
/// stops nothing and is not kept for the next statement. It interrupts the connection only through the registry of the
/// reads, under its lock.
#[derive(Clone)]
pub struct ReadCancel(Arc<ReadShared>);

impl ReadCancel {
    /// Interrupts the statement that works now, if one does: it fails with `aborted`.
    pub fn cancel(&self) {
        self.0.registry.lock().unwrap_or_else(PoisonError::into_inner).cancel(self.0.entry);
    }
}

/// The handle of a read as a user (`Database::begin_user_read`). Its requests are served in order, in one snapshot. Its
/// drop ends the read and does not wait.
pub struct UserRead {
    tx: SyncSender<ReadMsg>,
    cancel: ReadCancel,
    id: u64,
}

/// What the task of a read needs besides its reader and its queue.
pub(crate) struct ReadTask {
    /// The number of the read in the registry, for the log.
    pub(crate) id: u64,
    /// The WAL file of the database, for the log (the field `wal`, as the event `reads_stopped` has).
    pub(crate) wal: String,
    pub(crate) schema: Arc<Schema>,
    pub(crate) timer: Arc<dyn HookTimer>,
    /// The work budget of `explain` (`HookLimits::read_statement`).
    pub(crate) read_statement: Duration,
    pub(crate) user: User,
    pub(crate) scope: SqlScope,
    /// The most bytes of the answer of `all`, and SQLite's length limit.
    pub(crate) cap: usize,
    /// The end of the hold on the clock of `timer`: each request checks it.
    pub(crate) hold_end: Instant,
    /// The end of the hold on the real clock: an idle read waits until it. `None` for a held timer of tests.
    pub(crate) real_end: Option<Instant>,
}

impl UserRead {
    /// Starts the task of `task` with its reader `lease` and its queue.
    pub(crate) fn start(
        runtime: &tokio::runtime::Handle,
        task: ReadTask,
        lease: ReaderLease,
        tx: SyncSender<ReadMsg>,
        rx: Receiver<ReadMsg>,
    ) -> UserRead {
        let id = task.id;
        let shared = Arc::new(ReadShared {
            registry: lease.registry(),
            entry: id,
            end: Mutex::new(None),
            dropped: AtomicBool::new(false),
            collections: Mutex::new(BTreeSet::new()),
        });
        let served = shared.clone();
        // The task ends by itself at the end of the read; nobody waits for it.
        drop(ferrobase_spawn::spawn_blocking_on(runtime, move || task.run(lease, &rx, &served)));
        UserRead { tx, cancel: ReadCancel(shared), id }
    }

    /// The number of the read (one database numbers its reads).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The cancel of the statement that works now; another thread can hold it.
    #[must_use]
    pub fn canceller(&self) -> ReadCancel {
        self.cancel.clone()
    }

    async fn ask<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T, DbError> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        match self.tx.try_send(ReadMsg::Ask(request(reply))) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err(invalid(format!("more than {READ_QUEUE} requests of one read wait"))),
            Err(TrySendError::Disconnected(_)) => return Err(self.cancel.0.ended_error()),
        }
        answer.await.unwrap_or_else(|_| Err(self.cancel.0.ended_error()))
    }

    /// Runs one statement to its end and gives its rows (`read.all`): at most `ReadOptions::cap_bytes` of JSON, no row
    /// count. `timeout` is the work budget of the statement (1 ms to 30 s).
    ///
    /// # Errors
    ///
    /// `invalid_request` for a `timeout` out of range, and the errors of the assembly and of the statement:
    /// `too_many_rows` above the cap, `hook_timeout` (reason `read_statement`) past the budget, `aborted` for a cancel,
    /// `server_busy` after a stop round, `read_expired` after the hold.
    pub async fn all(&self, pieces: Vec<Piece>, values: Vec<SqlValue>, timeout: Duration) -> Result<Vec<SqlRow>, DbError> {
        check_timeout(timeout)?;
        self.ask(|reply| Request::All { pieces, values, timeout, reply }).await
    }

    /// The rows of `EXPLAIN QUERY PLAN` of one statement (`id`, `parent`, `detail`); the statement does not run, and its
    /// collections are not counted (ruling 28).
    ///
    /// # Errors
    ///
    /// As [`UserRead::all`].
    pub async fn explain(&self, pieces: Vec<Piece>, values: Vec<SqlValue>) -> Result<Vec<SqlRow>, DbError> {
        self.ask(|reply| Request::Explain { pieces, values, reply }).await
    }

    /// Opens the stream of one statement (`read.stream`): [`UserRead::next`] gives its batches. One stream at a time is
    /// open. `timeout` is the work budget of the statement: its prepare and the steps of all its batches.
    ///
    /// # Errors
    ///
    /// As [`UserRead::all`]; `invalid_request` while a stream of the read is open (ruling 29).
    pub async fn open(&self, pieces: Vec<Piece>, values: Vec<SqlValue>, timeout: Duration) -> Result<(), DbError> {
        check_timeout(timeout)?;
        self.ask(|reply| Request::Open { pieces, values, timeout, reply }).await
    }

    /// The next batch of the open stream: at most `batch` rows (1 to 1,000) and at most 1 MiB (one row may pass it
    /// alone). `None`: the stream ended, and its statement is closed.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a `batch` out of range or no open stream; the errors of a step (the stream is then closed).
    pub async fn next(&self, batch: usize) -> Result<Option<Vec<SqlRow>>, DbError> {
        if !(1..=MAX_STREAM_BATCH).contains(&batch) {
            return Err(invalid(format!("the batch of a stream must be 1 to {MAX_STREAM_BATCH} rows")));
        }
        self.ask(|reply| Request::Next { batch, reply }).await
    }

    /// Closes the open stream and finalizes its statement; with no open stream it does nothing.
    ///
    /// # Errors
    ///
    /// The end of the read (`server_busy`, `read_expired`).
    pub async fn close(&self) -> Result<(), DbError> {
        self.ask(|reply| Request::Close { reply }).await
    }

    /// Whether a statement of the reader of the read is busy (stepped and not reset or finalized; rusqlite's
    /// `Connection::is_busy`, which walks `sqlite3_next_stmt`).
    ///
    /// # Errors
    ///
    /// The end of the read.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn busy_for_tests(&self) -> Result<bool, DbError> {
        self.ask(|reply| Request::Busy { reply }).await
    }

    /// The collections that the statements of the read read so far (`read.table` and the collections of their rules),
    /// sorted, each once. Only a statement that ran counts (`all`, `open`; not `explain`).
    #[must_use]
    pub fn collections(&self) -> Vec<CollectionName> {
        self.cancel.0.collections.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }

    /// Ends the read and waits until it rolled back and gave its reader back. When the queue of the read is full (or the
    /// read has ended), it does not wait: the drop of the handle marks the read, and the task ends at its next message.
    pub async fn end(self) {
        let (reply, done) = tokio::sync::oneshot::channel();
        if self.tx.try_send(ReadMsg::End(Some(reply))).is_ok() {
            // The task ends also when the send fails; then nothing waits here.
            let _ = done.await;
        }
    }
}

impl Drop for UserRead {
    fn drop(&mut self) {
        self.cancel.0.dropped.store(true, Ordering::SeqCst);
        // A statement that works now stops (`aborted`): the end of a call during `all` or a stream gives its reader back
        // at once, not at the end of the work budget.
        self.cancel.cancel();
        // A full queue: the task sees `dropped` at its next message.
        let _ = self.tx.try_send(ReadMsg::End(None));
    }
}

/// `invalid_request` for a work budget out of 1 ms to 30 s.
fn check_timeout(timeout: Duration) -> Result<(), DbError> {
    if timeout < Duration::from_millis(1) || timeout > MAX_READ_TIMEOUT {
        return Err(invalid(format!("the timeout of a statement must be 1 to {} ms", MAX_READ_TIMEOUT.as_millis())));
    }
    Ok(())
}

/// The end of a read: why, and the reply of [`UserRead::end`].
type Ending = (ReadEnd, Option<tokio::sync::oneshot::Sender<()>>);

impl ReadTask {
    /// Serves the read until its end, then rolls back and gives the reader back (the drop of `lease`), and answers `end`.
    fn run(self, lease: ReaderLease, rx: &Receiver<ReadMsg>, shared: &ReadShared) {
        let (end, reply) = self.serve(&lease, rx, shared);
        match end {
            ReadEnd::Stopped => {
                tracing::warn!(event = "read_stopped", read = self.id, wal = %self.wal, "a stop round of the WAL ceiling ended a read as a user");
            }
            ReadEnd::Expired => {
                tracing::debug!(event = "read_expired", read = self.id, wal = %self.wal, "a read as a user held its snapshot for its hold; it ends");
            }
            ReadEnd::Ended | ReadEnd::Shutdown | ReadEnd::Failed(_) => {}
        }
        *shared.end.lock().unwrap_or_else(PoisonError::into_inner) = Some(end);
        // Order of ruling 8: the statements and the limits are gone (`serve` returned); now the reader goes back to the
        // pool, then the count of readers in use, then the `Arc<Database>`.
        drop(lease);
        if let Some(reply) = reply {
            let _ = reply.send(());
        }
    }

    /// Begins the transaction of the read and serves its messages; returns how it ended. The limits of the read are put
    /// back when it returns.
    fn serve(&self, lease: &ReaderLease, rx: &Receiver<ReadMsg>, shared: &ReadShared) -> Ending {
        let Some(conn) = lease.conn() else {
            return (ReadEnd::Failed(DbError::from(&QueryError::Internal("the read has no reader".into()))), None);
        };
        let _limits = match ReadLimits::install(conn, self.cap) {
            Ok(limits) => limits,
            Err(error) => return (ReadEnd::Failed(error), None),
        };
        if let Err(error) = conn.execute_batch("BEGIN DEFERRED") {
            return (ReadEnd::Failed(DbError::from(&storage(error))), None);
        }
        let mut session = Session {
            conn,
            ctx: ReadContext::new(conn, self.schema.clone(), self.scope.clone(), self.user.clone()),
            lease,
            shared,
            task: self,
            aborted_stream: false,
        };
        session.serve(rx)
    }
}

/// The state of the task of a read while it serves.
struct Session<'c, 't> {
    conn: &'c Connection,
    ctx: ReadContext<'c>,
    lease: &'t ReaderLease,
    shared: &'t ReadShared,
    task: &'t ReadTask,
    /// A cancel closed the open stream: the next `next` gets `aborted`.
    aborted_stream: bool,
}

/// What a stream gives back to the loop of the read: closed (the read goes on), or the end of the read.
type StreamEnd = Option<Ending>;

impl<'c> Session<'c, '_> {
    /// The end of a read that a stop round or `shutdown` stopped.
    fn stop_end(&self) -> ReadEnd {
        if self.lease.is_shutdown() { ReadEnd::Shutdown } else { ReadEnd::Stopped }
    }

    /// The next request; `Err` when the read ends. An idle read waits until the real end of its hold (ruling 11), and
    /// each request checks the hold on the clock of the timer.
    fn receive(&self, rx: &Receiver<ReadMsg>) -> Result<Request, Ending> {
        if self.lease.stopped() {
            return Err((self.stop_end(), None));
        }
        if self.shared.dropped.load(Ordering::SeqCst) {
            return Err((ReadEnd::Ended, None));
        }
        // After a failure that rolled the transaction back: each later request would read outside the snapshot.
        if let Some(error) = lost_snapshot(self.conn) {
            return Err((ReadEnd::Failed(error), None));
        }
        let message = match self.task.real_end {
            Some(end) => match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => return Err((ReadEnd::Expired, None)),
                Err(RecvTimeoutError::Disconnected) => return Err((ReadEnd::Ended, None)),
            },
            None => rx.recv().map_err(|_| (ReadEnd::Ended, None))?,
        };
        let request = match message {
            ReadMsg::Ask(request) => request,
            ReadMsg::End(reply) => return Err((ReadEnd::Ended, reply)),
            ReadMsg::Stop | ReadMsg::Shutdown => return Err((self.stop_end(), None)),
        };
        if self.lease.stopped() {
            let end = self.stop_end();
            request.refuse(if matches!(end, ReadEnd::Shutdown) { shut_down() } else { stopped_error() });
            return Err((end, None));
        }
        if self.task.timer.now() >= self.task.hold_end {
            request.refuse(expired());
            return Err((ReadEnd::Expired, None));
        }
        Ok(request)
    }

    /// Serves the requests of the read until its end.
    fn serve(&mut self, rx: &Receiver<ReadMsg>) -> Ending {
        loop {
            let request = match self.receive(rx) {
                Ok(request) => request,
                Err(ending) => return ending,
            };
            match request {
                Request::All { pieces, values, timeout, reply } => drop(reply.send(self.all(&pieces, &values, timeout))),
                Request::Explain { pieces, values, reply } => drop(reply.send(self.explain(&pieces, &values))),
                Request::Open { pieces, values, timeout, reply } => {
                    self.aborted_stream = false;
                    match self.open(&pieces, &values, timeout) {
                        Ok(opened) => {
                            let _ = reply.send(Ok(()));
                            if let Some(ending) = self.stream(opened, rx) {
                                return ending;
                            }
                        }
                        Err(error) => drop(reply.send(Err(error))),
                    }
                }
                Request::Next { reply, .. } => {
                    let error =
                        if std::mem::take(&mut self.aborted_stream) { aborted() } else { invalid("no stream of the read is open".into()) };
                    let _ = reply.send(Err(error));
                }
                Request::Close { reply } => drop(reply.send(Ok(()))),
                #[cfg(any(test, feature = "test-support"))]
                Request::Busy { reply } => drop(reply.send(Ok(self.conn.is_busy()))),
            }
        }
    }

    /// The start of the work of a statement: its time on the clock of the timer, and the deadline of its budget `left`.
    fn start(&self, left: Duration) -> (Instant, Deadline) {
        let at = self.task.timer.now();
        (at, Deadline { at: crate::database::later(at, left), real: at, limit: Limit::ReadStatement, cpu: None })
    }

    /// The time of the work since `start`.
    fn used(&self, start: Instant) -> Duration {
        self.task.timer.now().saturating_duration_since(start)
    }

    /// The answer of a section: a cancel that landed in it makes it `aborted`, whatever it gave (SQLite's interrupt can
    /// stay set while another statement of the connection is open).
    /// A statement that the progress handler stopped at the end of its budget is `hook_timeout` with reason
    /// `read_statement`, logged once here as `over_budget` logs it.
    fn finish<T>(&self, result: Result<T, RawFailure>, cancelled: bool) -> Result<T, DbError> {
        if cancelled {
            return Err(aborted());
        }
        result.map_err(RawFailure::into_db_error).map_err(|error| {
            if error.code == "hook_timeout" && error.reason.as_deref() == Some(Limit::ReadStatement.as_str()) {
                self.over_budget()
            } else {
                error
            }
        })
    }

    /// The error of a statement that used its work budget (`timeoutMs`), logged with the read and its database.
    fn over_budget(&self) -> DbError {
        tracing::error!(
            event = "hook_timeout",
            limit = Limit::ReadStatement.as_str(),
            read = self.task.id,
            wal = %self.task.wal,
            "a read statement used its work budget; it is stopped"
        );
        DbError::from(&crate::database::WriteError::HookTimeout { limit: Limit::ReadStatement, op: OpKind::Read })
    }

    /// Adds the collections of a statement that runs (ruling 28).
    fn count(&self, statement: &Statement) {
        self.shared.collections.lock().unwrap_or_else(PoisonError::into_inner).extend(statement.collections.iter().cloned());
    }

    /// The work of one request in one section: the assembly (its grant reads), the prepare and the steps. A cancel (a
    /// signal, the drop of the handle) that lands anywhere in it makes the answer `aborted`; the section opens before
    /// the assembly, so a cancel during the grant reads is kept, and the progress handler stops the statement at it.
    fn in_section<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<Result<T, RawFailure>, DbError>) -> Result<T, DbError> {
        self.lease.section(true);
        let result = work(self);
        let cancelled = self.lease.section(false);
        match result {
            _ if cancelled => Err(aborted()),
            Ok(result) => self.finish(result, false),
            Err(error) => Err(error),
        }
    }

    /// `all`: the assembly (its grant reads run before the read layer is on), then the prepare and the steps, with one
    /// budget, in one section.
    fn all(&mut self, pieces: &[Piece], values: &[SqlValue], timeout: Duration) -> Result<Vec<SqlRow>, DbError> {
        self.in_section(|session| {
            let (statement, names) = session.assemble(pieces, values)?;
            let watch = session.lease.watch();
            let (_, end) = session.start(timeout);
            let prepared = prepare_read(session.conn, (&statement, &names), end, &session.task.timer, &watch);
            if prepared.is_ok() {
                session.count(&statement);
            }
            Ok(prepared.and_then(|prepared| run_all(session.conn, prepared, session.task.cap, end, &session.task.timer)))
        })
    }

    /// `explain`, with the budget of `HookLimits::read_statement`; it counts no collection.
    fn explain(&mut self, pieces: &[Piece], values: &[SqlValue]) -> Result<Vec<SqlRow>, DbError> {
        self.in_section(|session| {
            let (statement, names) = session.assemble(pieces, values)?;
            let watch = session.lease.watch();
            let (_, end) = session.start(session.task.read_statement);
            Ok(explain(session.conn, (&statement, &names), end, &session.task.timer, &watch))
        })
    }

    /// The assembly of a statement, and the names of the connection. A failure of a read that a stop round or
    /// `shutdown` stopped meanwhile (it interrupts a grant read) is the stop, not the failure that the interrupt made.
    fn assemble(&mut self, pieces: &[Piece], values: &[SqlValue]) -> Result<(Statement, Arc<TableNames>), DbError> {
        assemble(pieces, values, &mut self.ctx).and_then(|statement| Ok((statement, self.ctx.names()?))).map_err(|error| {
            if !self.lease.stopped() {
                return error;
            }
            if self.lease.is_shutdown() { shut_down() } else { stopped_error() }
        })
    }

    /// The prepare of a stream: its statement, its column names and what is left of its budget.
    fn open(&mut self, pieces: &[Piece], values: &[SqlValue], timeout: Duration) -> Result<Opened<'c>, DbError> {
        let (statement, start, prepared) = self.in_section(|session| {
            let (statement, names) = session.assemble(pieces, values)?;
            let watch = session.lease.watch();
            let (start, end) = session.start(timeout);
            let prepared = prepare_read(session.conn, (&statement, &names), end, &session.task.timer, &watch);
            Ok(prepared.map(|prepared| (statement, start, prepared)))
        })?;
        let used = self.used(start);
        let names = column_names(&prepared.statement).map_err(RawFailure::into_db_error)?;
        if used > timeout {
            return Err(self.over_budget());
        }
        self.count(&statement);
        Ok(Opened { statement: prepared, names, left: timeout.saturating_sub(used) })
    }

    /// Serves the requests of the read while its stream is open. The stream closes at `close`, at its end, at an error of
    /// its statement and at a cancel; the statement is finalized when this returns. `all` and `explain` run beside it.
    fn stream(&mut self, opened: Opened<'c>, rx: &Receiver<ReadMsg>) -> StreamEnd {
        let Opened { statement: ReadStatement { mut statement, allowed, watch }, names, mut left } = opened;
        let mut rows = statement.raw_query();
        let mut pending = None;
        loop {
            let request = match self.receive(rx) {
                Ok(request) => request,
                Err(ending) => return Some(ending),
            };
            match request {
                Request::Next { batch, reply } => {
                    let (start, end) = self.start(left);
                    self.lease.section(true);
                    let step = Step { conn: self.conn, end, timer: &self.task.timer, allowed: &allowed, watch: &watch, cap: self.task.cap };
                    let result = step.batch(&mut rows, &names, &mut pending, batch);
                    let cancelled = self.lease.section(false);
                    let used = self.used(start);
                    match self.finish(result, cancelled) {
                        Ok(_) if used > left => {
                            let _ = reply.send(Err(self.over_budget()));
                            return None;
                        }
                        Ok(Some(found)) => {
                            left = left.saturating_sub(used);
                            let _ = reply.send(Ok(Some(found)));
                        }
                        Ok(None) => {
                            let _ = reply.send(Ok(None));
                            return None;
                        }
                        Err(error) => {
                            let _ = reply.send(Err(error));
                            return None;
                        }
                    }
                }
                Request::All { pieces, values, timeout, reply } => {
                    let rows = self.all(&pieces, &values, timeout);
                    if self.closed_by_cancel(&rows, reply) {
                        return None;
                    }
                }
                Request::Explain { pieces, values, reply } => {
                    let rows = self.explain(&pieces, &values);
                    if self.closed_by_cancel(&rows, reply) {
                        return None;
                    }
                }
                Request::Open { reply, .. } => {
                    let _ = reply.send(Err(invalid("a stream of the read is open: close it before another opens".into())));
                }
                Request::Close { reply } => {
                    let _ = reply.send(Ok(()));
                    return None;
                }
                #[cfg(any(test, feature = "test-support"))]
                Request::Busy { reply } => drop(reply.send(Ok(self.conn.is_busy()))),
            }
        }
    }

    /// Answers `all` or `explain` beside a stream. A cancel that landed in it closes the stream too: SQLite's interrupt
    /// stays set while the stream's statement is open, so the stream's next step would fail. Returns true then.
    fn closed_by_cancel(&mut self, rows: &Result<Vec<SqlRow>, DbError>, reply: Reply<Vec<SqlRow>>) -> bool {
        let closed = rows.as_ref().is_err_and(|error| error.code == "aborted");
        let _ = reply.send(rows.clone());
        self.aborted_stream = closed;
        closed
    }
}

/// An open stream: its prepared statement, its column names and what is left of its work budget.
struct Opened<'c> {
    statement: ReadStatement<'c>,
    names: Vec<String>,
    left: Duration,
}

/// The steps of one batch of a stream.
struct Step<'a, 'c> {
    conn: &'c Connection,
    end: Deadline,
    timer: &'a Arc<dyn HookTimer>,
    allowed: &'a Allowed,
    watch: &'a Watch,
    /// The cap of the read: the most bytes of one row.
    cap: usize,
}

impl Step<'_, '_> {
    /// At most `batch` rows and at most [`MAX_STREAM_BATCH_BYTES`] (one row may pass it alone), under the read layer and
    /// the progress handler. A row over `cap` bytes is `too_many_rows`, counted before its values are copied. A row that
    /// would pass the bytes of the batch waits in `pending` for the next batch. `None` at the end.
    fn batch(
        &self,
        rows: &mut rusqlite::Rows<'_>,
        names: &[String],
        pending: &mut Option<(SqlRow, usize)>,
        batch: usize,
    ) -> Result<Option<Vec<SqlRow>>, RawFailure> {
        let _fence = read_fence(self.conn, (self.end, self.timer), self.allowed, &Arc::default(), self.watch)?;
        let mut out = Vec::new();
        let mut bytes = 0_usize;
        if let Some((row, size)) = pending.take() {
            bytes = size;
            out.push(row);
        }
        while out.len() < batch && bytes < MAX_STREAM_BATCH_BYTES {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(error) => return Err(step_failure(self.watch, error, self.end.limit)),
            };
            // The bytes of the row first, before any value is copied: one row can hold many values of the cap each.
            let mut size = 0_usize;
            for (index, name) in names.iter().enumerate() {
                let value = row.get_ref(index).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
                size = size.saturating_add(member_size(name, value));
                if size > self.cap {
                    return Err(refused("too_many_rows", format!("a row of the stream is larger than {} bytes", self.cap), None));
                }
            }
            let mut object = SqlRow::new();
            for (index, name) in names.iter().enumerate() {
                let value = row.get_ref(index).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
                object.insert(name.clone(), json_value(name, value)?);
            }
            if !out.is_empty() && bytes.saturating_add(size) > MAX_STREAM_BATCH_BYTES {
                *pending = Some((object, size));
                break;
            }
            bytes = bytes.saturating_add(size);
            out.push(object);
        }
        Ok(if out.is_empty() { None } else { Some(out) })
    }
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

    /// A read whose transaction is open keeps its snapshot; one whose transaction SQLite rolled back (here by hand, as
    /// SQLite does after `SQLITE_FULL` or an I/O error) ends with `storage`.
    #[test]
    fn a_read_with_no_transaction_has_lost_its_snapshot() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch("BEGIN DEFERRED").unwrap();
        assert!(lost_snapshot(&conn).is_none(), "an open transaction");
        conn.execute_batch("ROLLBACK").unwrap();
        let error = lost_snapshot(&conn).expect("no transaction");
        assert_eq!(error.code, "storage", "{error:?}");
    }

    /// The size of a member is the length of `"name":value,` as `serde_json` writes it: exact for a text and an
    /// integer, at least the length for a real.
    #[test]
    fn member_size_is_the_json_length() {
        let texts = ["", "plain", "a\"b\\c", "line\nfeed\ttab\r", "\u{1}\u{1f}\u{8}\u{c}", "é ß 日本", "\u{7f}"];
        for text in texts {
            let written = serde_json::to_string(&serde_json::json!({ text: text })).unwrap();
            // The object of one member: `{` and `}` in place of the one comma of a member.
            assert_eq!(member_size(text, ValueRef::Text(text.as_bytes())), written.len() - 1, "{text:?}");
        }
        for int in [0_i64, 7, -7, 10, 99, 100, -100, i64::MAX, i64::MIN] {
            let written = serde_json::to_string(&serde_json::json!({ "n": int })).unwrap();
            assert_eq!(member_size("n", ValueRef::Integer(int)), written.len() - 1, "{int}");
        }
        for real in [0.1_f64, -1.797_693_134_862_315_7e308, 5e-324, 123_456.789] {
            let written = serde_json::to_string(&serde_json::json!({ "r": real })).unwrap();
            assert!(member_size("r", ValueRef::Real(real)) >= written.len() - 1, "{real}");
        }
        assert_eq!(member_size("z", ValueRef::Null), r#"{"z":null}"#.len() - 1);
    }

    fn statement(text: &str) -> Statement {
        Statement { text: text.into(), values: vec![], tables: BTreeSet::new(), collections: BTreeSet::new() }
    }

    fn books_mine() -> CollectionName {
        CollectionName::parse("books/mine").unwrap()
    }

    /// A `storage` cause of a fragment (it can hold the SQL of a grant read) never reaches the message; the other errors
    /// keep their mapping.
    #[test]
    fn a_fragment_error_holds_no_rule() {
        let cause = QueryError::Storage(r#"no such column: x in SELECT DISTINCT o0."g" FROM main."books_mine" WHERE owner = ?1"#.into());
        let mapped = fragment_error(&books_mine(), &cause);
        assert_eq!(mapped.code, "storage");
        for part in ["SELECT", "books_mine", "owner", "no such column"] {
            assert!(!mapped.message.contains(part), "{part}: {}", mapped.message);
        }
        for other in [QueryError::Stopped, QueryError::UnknownCollection(books_mine())] {
            assert_eq!(fragment_error(&books_mine(), &other), DbError::from(&other));
        }
    }

    /// End to end: the grant read of a rule whose `exists` table is gone fails at its prepare, and its cause names the
    /// table of the rule; the mapped error holds none of it.
    #[test]
    fn a_failed_grant_read_holds_no_rule() {
        let schema = Schema::from_compiled(
            &crate::names::PackageName::parse("t").unwrap(),
            r#"{
                "formatVersion": 7,
                "collections": {
                    "items": {
                        "fields": { "f": { "type": "int", "required": false } },
                        "indexes": [],
                        "rules": { "read": { "_exists": { "_collection": "extras", "_on": { "h": { "_field": "f" }, "owner": { "_user": "id" } } } } }
                    },
                    "extras": {
                        "fields": { "h": { "type": "int", "required": false }, "owner": { "type": "text", "required": false } },
                        "indexes": [], "rules": {}
                    }
                }
            }"#,
        )
        .unwrap();
        let conn = crate::connection::open_in_memory().unwrap();
        // Only the table of `items`: the table of the `exists` is gone.
        conn.execute_batch(r#"CREATE TABLE "t_items" ("id" TEXT PRIMARY KEY NOT NULL, "f" INTEGER) STRICT;"#).unwrap();
        let items = CollectionName::parse("t/items").unwrap();
        let mut scope = ReadScope::new(crate::scalar::test_user("u1", "member"));
        let failure = fragment(&conn, &schema, &items, &mut scope).unwrap_err();
        let QueryError::Storage(cause) = &failure else { panic!("{failure:?}") };
        assert!(cause.contains("t_extras"), "the cause names the table of the rule: {cause}");
        let mapped = fragment_error(&items, &failure);
        assert_eq!(mapped.code, "storage");
        for part in ["SELECT", "t_extras", "owner", "\"h\""] {
            assert!(!mapped.message.contains(part), "{part}: {}", mapped.message);
        }
    }

    /// `VACUUM` passes the read layer (`VACUUM INTO lower(…)` shows only an allowed function), so the read refuses it by
    /// its keyword.
    #[test]
    fn vacuum_is_refused_by_its_keyword() {
        let conn = crate::connection::open_in_memory().unwrap();
        let failure = prepare_read(&conn, (&statement("VACUUM INTO lower('unused')"), &Arc::default()), far(), &timer(), &Watch::default())
            .map(|_| ())
            .unwrap_err();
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
