//! Raw SQL of server code (spec section 6.5): one statement with bound values, under SQLite's authorizer and
//! progress handler.
//!
//! The raw layer of the authorizer chain ([`crate::authorizer`]) is an allow-list: each action that is not named here
//! is refused, so an action that a later SQLite adds is refused too. It refuses the schema (each `CREATE`, `DROP`,
//! `ALTER`, `REINDEX`, `ANALYZE`), each `PRAGMA` (also the table-valued `pragma_*` functions), `ATTACH`, `DETACH`, the
//! statements of a transaction and of a savepoint, a write to a table whose name starts with `_` or `sqlite_` or that
//! is not in `main`, an update of `id`, `_seq` or `_version` in any table, a read of a table whose name starts with
//! `_` or `sqlite_` (the server's tables, the private tables of the auth crate of part 1c, SQLite's own; server code
//! reaches an internal table only through a primitive), and each function that is not on [`ALLOWED_SQL_FUNCTIONS`]. A
//! statement that the authorizer does not see at all (an empty text, a comment) is refused too, and `VACUUM` is refused
//! by its keyword: SQLite asks the authorizer nothing about it (`VACUUM INTO f(x)` shows only the call of `f`). Raw SQL
//! cannot set `_seq` or `_version`: an `INSERT` can name them (SQLite's insert action has no
//! columns), so the commit writes both for each row that a raw statement made or changed (`crate::stamp`).
//!
//! The raw layer, the progress handler and the limits of `raw_limits` are on from before the statement is prepared
//! until it is finalized (a [`Fence`] takes them off when it is dropped, also on an error or a panic). No statement of
//! the server is prepared or runs in that time, so the server's own statements never run under them; and a statement
//! that SQLite prepares again while it runs (after a change of the schema by another connection) is prepared again
//! under them. A raw statement is always prepared through `Batch`, never taken from the statement cache. The layers of
//! the connection (the guard of the auth tables) also judge each action of a raw statement, and they stay after it.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::Instant,
};

use rusqlite::{
    Batch, Connection, ErrorCode, Statement,
    fallible_iterator::FallibleIterator as _,
    hooks::{AuthAction, AuthContext, TransactionOperation},
    limits::Limit as SqlLimit,
    types::{ToSqlOutput, ValueRef},
};

use crate::{
    authorizer,
    capture::{Capture, RawMark, check_new_rows, has_net_change},
    connection::MAX_STORED_VALUE_BYTES,
    database::{
        Begun, Deadline, Feed, HookTimer, QueryError, Tools, WriteClaim, WriteError, begin_batch, finish_batch, transaction_gone,
        write_storage,
    },
    names::PackageName,
    packages::PackageAccess,
    progress::{Ends, Stop},
    scalar::MAX_INT,
    schema::Schema,
    server_read::MAX_FIND_ROWS,
    session::{DbError, Limit, OpKind, Origin},
};

/// The package of a raw statement and what it can address (spec 7.2, ruling 11 of plan 4a-2). A statement of server code
/// that reads or writes a table of a package that `package` cannot address is refused with `sql_not_a_peer`, also when a
/// trigger of the statement's table does it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlScope {
    /// The package of the code that runs the statement.
    pub package: PackageName,
    /// The installed packages and the peers of each.
    pub access: Arc<PackageAccess>,
}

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
// It is also the length limit of a raw write (`raw_limits`), so it must be equal to the store limit, not only at most
// it: below the store limit, raw SQL could not store a value that other writes store; above it, raw SQL could store a
// value that no read can load.
const _: () = assert!(MAX_SQL_RESULT_BYTES == MAX_STORED_VALUE_BYTES);

/// The most bytes of the text of one raw statement: 256 KiB, the size that spec section 13 gives a job payload.
pub const MAX_SQL_TEXT_BYTES: usize = 256 * 1024;

/// The functions that give no error for any value, under the limits of a read. A read statement that calls another
/// function has a barrier on its fragments (`read_scan`, `read_fragment`): else the error of a call on a hidden row
/// would tell that the row exists. A function is here only with a reason, and `each_total_function_never_raises` calls
/// each one. Not here, for example: `abs` and `sum` (integer overflow), `like`, `glob` and the json functions (a bad
/// argument), `concat`, `replace`, `printf` and their kin (a result above the length limit), `upper`, `lower` and
/// `trim` (their own buffers pass the length limit).
pub const TOTAL_SQL_FUNCTIONS: &[&str] = &[
    // No argument: a flag of the connection.
    "ferrobase_auth_scope",
    // No argument: one setting.
    "ferrobase_owner_role",
    "avg",               // Sums integers as a float on overflow: no error.
    "changes",           // No argument: a counter of the connection.
    "coalesce",          // Gives one of its arguments.
    "count",             // Counts rows.
    "cume_dist",         // A position in the window: no value of a row.
    "current_date",      // No argument: the clock.
    "current_time",      // No argument: the clock.
    "current_timestamp", // No argument: the clock.
    // With `localtime`, the date functions raise only when the C `localtime_r` fails. SQLite gives it a time from 1970
    // to 2038 also for a value of another year (`toLocaltime`), so no value of a row makes it fail.
    "date",              // A bad time value gives NULL; the result is short.
    "datetime",          // As `date`.
    "dense_rank",        // A position in the window.
    "first_value",       // Gives a value of a row of the window.
    "if",                // Gives one of its arguments.
    "ifnull",            // Gives one of its arguments.
    "iif",               // Gives one of its arguments.
    "instr",             // Gives a position: it makes no text.
    "julianday",         // As `date`; the result is a number.
    "last_insert_rowid", // No argument: a counter of the connection.
    "last_value",        // Gives a value of a row of the window.
    "length",            // Gives a number.
    "likelihood",        // Gives its argument; a bad second argument fails the prepare, before any row.
    "likely",            // Gives its argument.
    "max",               // Gives one of its arguments.
    "min",               // Gives one of its arguments.
    "nullif",            // Gives its first argument or NULL.
    "octet_length",      // Gives a number.
    "percent_rank",      // A position in the window.
    "random",            // No argument: a number.
    "rank",              // A position in the window.
    "round",             // Clamps its digit count, and its text is short.
    "row_number",        // A position in the window.
    "sign",              // Gives -1, 0, 1 or NULL.
    "substr",            // The result is never longer than the argument.
    "substring",         // The same function as `substr`.
    "time",              // As `date`.
    "total",             // Sums as a float: no error.
    "total_changes",     // No argument: a counter of the connection.
    "typeof",            // Gives a short name.
    "unicode",           // Gives a number.
    "unixepoch",         // As `date`; the result is a number.
    "unlikely",          // Gives its argument.
];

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
    // The scope flag of the guard of part 1c (`guard::AUTH_SCOPE_FUNCTION`): it reads only the flag, which is 0 for each
    // raw statement. The insert trigger of `users` calls it, so a raw insert of a user is judged by that trigger.
    "ferrobase_auth_scope",
    // The owner role of the last-owner triggers (`guard::OWNER_ROLE_FUNCTION`, plan mail-1b, ruling R19): it reads only
    // the setting `auth.firstRole`, which is no secret. The update and delete triggers of `users` call it, so a raw
    // write of a user is judged by them.
    "ferrobase_owner_role",
    // The tag of a new user (`guard::USER_TAG_FUNCTION`): a random text and no data. The insert trigger of `users` calls
    // it.
    "ferrobase_user_tag",
    "first_value",
    // The case fold of `crate::text_keys`: a pure function of its argument.
    "fold",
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
    // The natural sort key of `crate::text_keys`: a pure function of its argument.
    "natural",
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

/// True when a read of the internal table `table` is allowed: a statement that SQLite or FTS5 prepares while the
/// statement runs (`prepared`, see `Seen::prepared`), a trigger of a search index that reads its index
/// (`index_trigger_write`), or a shadow table of a search index, which FTS5 reads while a raw write of its collection is
/// prepared (it holds the text of rows that raw SQL reads in the collection). Each other read of a table whose name
/// starts with `_` or `sqlite_` is refused: the server's tables and the private tables of the auth crate (part 1c) are
/// never readable from raw SQL, whatever a layer of the connection does (the ruling after the final review of 3a). The
/// one other reader is a statement of an auth trigger (`auth_trigger`), which a raw write of `users` runs.
fn internal_read(table: &str, accessor: Option<&str>, prepared: bool, auth_triggers: &[&str]) -> bool {
    prepared || index_trigger_write(table, accessor) || index_shadow_write(table) || auth_trigger(accessor, auth_triggers)
}

/// True when `accessor` is a trigger of the auth crate (`AuthGuard::triggers`; none before the guard is set). A raw
/// write of `users` runs these triggers, and their statements write the change rows and delete the private rows of a
/// deleted user (spec 5.5, ruling R-f). Raw SQL cannot make or change a trigger, and the guard refuses an object with
/// such a name, so no statement of server code passes as one.
fn auth_trigger(accessor: Option<&str>, auth_triggers: &[&str]) -> bool {
    accessor.is_some_and(|name| auth_triggers.iter().any(|trigger| trigger.eq_ignore_ascii_case(name)))
}

/// The first keyword of `text`, after white space, comments and empty statements: the keyword of the statement that
/// `Batch` prepares first. `None` when the text has no keyword there.
pub(crate) fn first_keyword(text: &str) -> Option<&str> {
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ';');
        if let Some(line) = rest.strip_prefix("--") {
            rest = line.split_once('\n').map_or("", |(_, after)| after);
        } else if let Some(block) = rest.strip_prefix("/*") {
            rest = block.split_once("*/").map_or("", |(_, after)| after);
        } else {
            break;
        }
    }
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// True when `text` holds the keyword `REPLACE` (`REPLACE INTO`, `INSERT OR REPLACE`, `UPDATE OR REPLACE`): a word
/// `replace` in any letter case, outside text values, quoted names and comments, that is not a call of the function
/// `replace(…)`. SQLite gives the authorizer no action for the conflict mode of a statement, so the text is read.
fn has_replace_keyword(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &text[at..];
        let skip_to = |closing: &str, from: usize| rest[from..].find(closing).map_or(text.len(), |end| at + from + end + closing.len());
        match bytes[at] {
            b'\'' => at = skip_to("'", 1),
            b'"' => at = skip_to("\"", 1),
            b'`' => at = skip_to("`", 1),
            b'[' => at = skip_to("]", 1),
            b'-' if rest.starts_with("--") => at = skip_to("\n", 2),
            b'/' if rest.starts_with("/*") => at = skip_to("*/", 2),
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
                let after = past_space_and_comments(&rest[end..]);
                if rest[..end].eq_ignore_ascii_case("replace") && !after.starts_with('(') {
                    return true;
                }
                at += end;
            }
            _ => at += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    false
}

/// `text` after its leading white space and comments.
fn past_space_and_comments(text: &str) -> &str {
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(line) = rest.strip_prefix("--") {
            rest = line.split_once('\n').map_or("", |(_, after)| after);
        } else if let Some(block) = rest.strip_prefix("/*") {
            rest = block.split_once("*/").map_or("", |(_, after)| after);
        } else {
            return rest;
        }
    }
}

/// The refusal of a replace of a `users` row (follow-up of item 4 of the final review of 1c).
const REPLACE_OF_A_USER: &str = "raw SQL cannot replace a row of users (REPLACE, INSERT OR REPLACE, UPDATE OR REPLACE): a \
     replace deletes the old row first, and with it the user's credentials and sessions. Change a user with INSERT ... \
     ON CONFLICT (id) DO UPDATE SET ..., or remove one with DELETE";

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

pub(crate) fn refused(code: &'static str, message: String, field: Option<String>) -> RawFailure {
    RawFailure::Refused(DbError { code, message, field, reason: None })
}

/// The refusal of an action of the allow-list or of a layer of the connection: `audit_read_only` for a write of the audit
/// log, else `forbidden_sql`.
pub(crate) fn forbidden(message: impl Into<String>) -> RawFailure {
    let message = message.into();
    let code = if crate::audit::is_read_only_refusal(&message) { crate::audit::AUDIT_READ_ONLY } else { "forbidden_sql" };
    refused(code, message, None)
}

/// What the authorizer saw while a statement was prepared.
#[derive(Default)]
struct Seen {
    /// The number of actions.
    actions: usize,
    /// The first refused action, as the message of `forbidden_sql`.
    denied: Option<String>,
    /// The first action on a table of a package that the package of the statement cannot address, as the message of
    /// `sql_not_a_peer`. It comes before `denied`: the refusal is of a package, not of the allow-list.
    not_a_peer: Option<String>,
    /// The statement of server code was prepared and checked: an action that comes now is of a statement that SQLite or
    /// a module (FTS5) prepares while the statement runs, not of the text of server code.
    prepared: bool,
    /// The statement of server code itself (no trigger) inserts or updates a row of `users`.
    writes_users: bool,
}

/// Whether raw SQL may write the table `table` of the database `database`: a table of `main` whose name does not
/// start with `_` (the server's tables) or `sqlite_` (SQLite's own tables). The server tables that a raw write of a
/// collection reaches are those of its search index (part 1d): the index, only from a trigger of that index
/// (`accessor`, see [`index_trigger_write`]), and the shadow tables of the index, only from the statements that FTS5
/// prepares while the statement runs (`prepared`, see [`index_shadow_write`]). A raw write of `users` reaches the
/// private tables of the auth crate through its triggers only (see [`auth_trigger`]). A refused write that a trigger
/// does names that trigger: the statement of server code does not name the table.
fn writable(table: &str, database: Option<&str>, accessor: Option<&str>, prepared: bool, auth_triggers: &[&str]) -> Result<(), String> {
    // The audit log is a table of core, which the peer check lets through: only the core writes it (design 4.4), also from
    // a trigger that the statement runs. Load-bearing second line: the layer of the connection (`audit::read_only_layer`)
    // refuses the same write, and this check holds if a later change of that layer misses a case. Keep both.
    if table.eq_ignore_ascii_case(crate::audit::AUDIT_COLLECTION) {
        return Err(crate::audit::READ_ONLY_MESSAGE.to_string());
    }
    if database != Some("main") {
        return Err(format!("raw SQL cannot write the table \"{table}\": it is not in the main database"));
    }
    if index_trigger_write(table, accessor) || (prepared && index_shadow_write(table)) || auth_trigger(accessor, auth_triggers) {
        return Ok(());
    }
    if table.starts_with('_') {
        return Err(match accessor {
            Some(trigger) => format!(
                "raw SQL cannot write the server table \"{table}\": the trigger \"{trigger}\" that the statement runs writes it, \
                 and only a trigger of the auth crate or of a search index may write a server table"
            ),
            None => format!("raw SQL cannot write the server table \"{table}\""),
        });
    }
    if table.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("sqlite_")) {
        return Err(format!("raw SQL cannot write the SQLite table \"{table}\""));
    }
    Ok(())
}

/// True when `table` is the search index of a collection (part 1d) and `accessor` is one of the triggers of that index:
/// a raw write of the collection runs the triggers that keep the index equal to its rows. The migrations make the
/// triggers, and raw SQL cannot make one (`CreateTrigger` is refused), so a statement of server code cannot reach the
/// index in another way. The names come from the search engine: the collection's table is the name of the index with
/// its first `_` and its last `:` part taken off, and the engine must give that index and that trigger for it.
fn index_trigger_write(table: &str, accessor: Option<&str>) -> bool {
    let Some(trigger) = accessor else { return false };
    let Some((collection, _)) = table.strip_prefix('_').and_then(|rest| rest.rsplit_once(':')) else { return false };
    let names = crate::search::engine().names(collection);
    names.index == table && names.triggers.iter().any(|name| name == trigger)
}

/// True when `table` is a shadow table of the search index of a collection. Only FTS5 writes one: the writer connection
/// has `SQLITE_DBCONFIG_DEFENSIVE` on, so a statement of server code that names a shadow table cannot write it, and the
/// authorizer lets the write through only after the statement of server code was prepared and checked.
fn index_shadow_write(table: &str) -> bool {
    let Some((collection, _)) = table.strip_prefix('_').and_then(|rest| rest.rsplit_once(':')) else { return false };
    crate::search::engine().names(collection).shadow_tables.iter().any(|name| name == table)
}

/// The message of the refusal of an action on a table of a package that `scope` cannot address; `None` for a table of core,
/// of the package itself, of a peer, and for an action that names no table. A trigger action is judged the same way: a
/// trigger of a table of the package cannot write the table of a package that the package cannot address.
///
/// The table of the collection that a search-index table (`_<table>:<part>`, lower case) belongs to; `table` itself for
/// each other table.
fn index_base(table: &str) -> &str {
    table.strip_prefix('_').and_then(|rest| rest.split_once(':')).map_or(table, |(base, _)| base)
}

/// Each write is judged against the package whose code makes it:
/// - a write that has no trigger name and is the target of the statement: the package of the caller (itself, a peer);
/// - a write that has no trigger name and is not the target: a foreign-key action of SQLite (cascade, set-null, restrict),
///   which it compiles into the statement as steps with no trigger name. A relation of the dependant's schema declares it,
///   and the schema check held that relation to a peer, so it passes at any depth;
/// - an action inside a trigger: the package that owns the table of the trigger (the triggers of the search index of a
///   table belong to that table's package): its own tables, and its peers.
///
/// A read is judged for the same package, and also passes when it is a step of a foreign-key action: the table has a
/// foreign key to a table that the statement wrote already. This holds inside a trigger too: SQLite compiles the
/// foreign-key check of a write inside a trigger (the scan of the child tables) into the trigger's program, so those
/// reads carry the trigger's name.
pub(crate) struct PeerCheck {
    scope: SqlScope,
    /// Who is checked, for the message: `raw SQL` or `a record write`.
    what: &'static str,
    triggers: Triggers,
    /// The first table that the statement wrote: the target of the statement.
    target: Option<String>,
    /// The tables (lower case) that the statement wrote so far. A check lives for one statement.
    written: BTreeSet<String>,
}

/// The table of each trigger of the database, as one connection last read it, with the `schema_version` of that read.
/// The owner of a connection keeps one beside it: a statement reads the map again only when the schema changed (a
/// migration, a package apply), so a batch of many ops does not scan `sqlite_master` for each op.
#[derive(Default)]
pub struct TriggerMap {
    cached: Mutex<Option<(i64, Triggers)>>,
}

/// The table (lower case) of each trigger of the database (lower case).
type Triggers = Arc<BTreeMap<String, String>>;

impl TriggerMap {
    /// The map for the schema that `conn` sees now.
    ///
    /// # Errors
    ///
    /// The error of SQLite when it cannot read `PRAGMA schema_version` or `sqlite_master`.
    fn of(&self, conn: &Connection) -> rusqlite::Result<Triggers> {
        let version: i64 = conn.query_row("PRAGMA schema_version", [], |row| row.get(0))?;
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((read_at, map)) = cached.as_ref()
            && *read_at == version
        {
            return Ok(map.clone());
        }
        let map: BTreeMap<String, String> = conn
            .prepare("SELECT lower(name), lower(tbl_name) FROM sqlite_master WHERE type = 'trigger'")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let map = Arc::new(map);
        *cached = Some((version, map.clone()));
        Ok(map)
    }
}

impl PeerCheck {
    /// A check of one statement on `conn`: it takes the triggers of the database from `triggers` now, before the layer
    /// of the statement is pushed, because the authorizer gives the name of a trigger and not its table.
    ///
    /// # Errors
    ///
    /// The error of SQLite when the triggers cannot be read: the statement must not run with an unknown owner for each
    /// trigger.
    pub(crate) fn new(scope: SqlScope, what: &'static str, conn: &Connection, triggers: &TriggerMap) -> rusqlite::Result<PeerCheck> {
        let triggers = triggers.of(conn)?;
        Ok(PeerCheck { scope, what, triggers, target: None, written: BTreeSet::new() })
    }

    pub(crate) fn refusal(&mut self, context: &AuthContext<'_>) -> Option<String> {
        let (table_name, writes) = match context.action {
            AuthAction::Read { table_name, .. } => (table_name, false),
            AuthAction::Insert { table_name } | AuthAction::Update { table_name, .. } | AuthAction::Delete { table_name } => {
                (table_name, true)
            }
            _ => return None,
        };
        let table = table_name.to_ascii_lowercase();
        let access = &self.scope.access;
        let acting = context
            .accessor
            .and_then(|trigger| self.triggers.get(&trigger.to_ascii_lowercase()))
            .and_then(|trigger_table| access.owner_of(trigger_table))
            .unwrap_or(&self.scope.package);
        let allowed = match access.owner_of(table_name) {
            None => true,
            Some(owner) if access.can_address(acting, Some(owner)) => true,
            Some(_) if writes && context.accessor.is_some() => false,
            Some(_) if writes => self.target.as_ref().is_some_and(|target| *target != table),
            // The index tables of a search index are read by the index triggers of the table that was written.
            Some(_) => access.relates_to_any(&table, &self.written) || self.written.contains(index_base(&table)),
        };
        if !allowed {
            let owner = access.owner_of(table_name).map_or_default(PackageName::as_str);
            return Some(format!(
                "{} of the package \"{acting}\" cannot reach the table \"{table_name}\": it belongs to the package \"{owner}\", which is not a peer",
                self.what
            ));
        }
        if writes {
            self.target.get_or_insert_with(|| table.clone());
            self.written.insert(table);
        }
        None
    }
}

/// The allow-list of the authorizer. The message of a refusal names the action and its table, column or function,
/// and never a value of the statement (a `PRAGMA` value, a file name). `prepared`: see `Seen::prepared`. `auth_triggers`:
/// see [`auth_trigger`].
fn judge(context: &AuthContext<'_>, prepared: bool, auth_triggers: &[&str]) -> Result<(), String> {
    match context.action {
        AuthAction::Select | AuthAction::Recursive => Ok(()),
        AuthAction::Read { table_name, .. } => {
            let lower = table_name.to_ascii_lowercase();
            if lower.starts_with("pragma_") || lower == "dbstat" {
                Err(format!("raw SQL cannot read \"{table_name}\": it is a PRAGMA or a view of the file"))
            } else if (lower.starts_with('_') || lower.starts_with("sqlite_"))
                && !internal_read(table_name, context.accessor, prepared, auth_triggers)
            {
                Err(format!(
                    "raw SQL cannot read \"{table_name}\": it is a table of the server or of SQLite; server code reaches it only through a primitive"
                ))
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
        AuthAction::Insert { table_name } | AuthAction::Delete { table_name } => {
            writable(table_name, context.database_name, context.accessor, prepared, auth_triggers)
        }
        AuthAction::Update { table_name, column_name } => {
            writable(table_name, context.database_name, context.accessor, prepared, auth_triggers)?;
            // The id of a row is its identity for the clients and for the keys of writes: no raw statement changes it,
            // in any table. The search index keeps its own rows (its triggers and FTS5's own statements).
            let index = index_trigger_write(table_name, context.accessor) || (prepared && index_shadow_write(table_name));
            let id = !index && column_name.eq_ignore_ascii_case("id");
            if id || ["_seq", "_version"].iter().any(|system| system.eq_ignore_ascii_case(column_name)) {
                return Err(format!("raw SQL cannot update the column \"{column_name}\" of \"{table_name}\""));
            }
            Ok(())
        }
        // FTS5 reads `data_version` (a counter of the file, read only) in a statement of its own while a write of a
        // collection with a search index runs (part 1d). The text of server code may not run it (`prepared` is false
        // then).
        AuthAction::Pragma { pragma_name, pragma_value: None } if prepared && pragma_name.eq_ignore_ascii_case("data_version") => Ok(()),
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

/// The most bytes of the pattern of `LIKE` and `GLOB` in a raw statement. SQLite's default is 50,000; the match of a
/// pattern with many `%` costs time inside one call, where the progress handler does not run.
const MAX_LIKE_PATTERN_BYTES: i32 = 1000;

/// The most `?` markers of a raw statement. SQLite's default is 32,766; the text of server code is a template, so
/// its count of values is fixed in the source.
const MAX_SQL_VALUES: i32 = 1000;

/// The limits of SQLite that the fence sets while a raw statement is prepared and runs, with their values. Each is
/// put back when the fence is dropped. The other limits stay at their defaults: `EXPR_DEPTH` (1,000),
/// `COMPOUND_SELECT` (500), `FUNCTION_ARG` (127), `COLUMN` (2,000) and `VDBE_OP` are bounded already, and their cost at
/// prepare is bounded by the length of the text; `TRIGGER_DEPTH` (1,000): recursive triggers are ON on the writer (the
/// search indexes need them, part 1d), so a trigger of a migration that writes its own table can fire again up to this
/// depth; raw SQL cannot make a trigger (`CreateTrigger` is refused), and the progress handler stops the statement at
/// its end at any depth; `ATTACHED` does not apply (`ATTACH` is refused); `WORKER_THREADS` is 0.
fn raw_limits() -> [(SqlLimit, i32); 4] {
    let bytes = |count: usize| i32::try_from(count).unwrap_or(i32::MAX);
    [
        // A value larger than a result can hold is refused when SQLite makes it, before any memory is taken for it
        // (`printf`, `randomblob`, `zeroblob`, `group_concat` check this limit).
        (SqlLimit::SQLITE_LIMIT_LENGTH, bytes(MAX_SQL_RESULT_BYTES)),
        (SqlLimit::SQLITE_LIMIT_SQL_LENGTH, bytes(MAX_SQL_TEXT_BYTES)),
        (SqlLimit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, MAX_LIKE_PATTERN_BYTES),
        (SqlLimit::SQLITE_LIMIT_VARIABLE_NUMBER, MAX_SQL_VALUES),
    ]
}

/// A layer of the authorizer chain, the progress handler and a set of SQLite limits on a connection while it lives. The
/// drop takes the layer off the chain (and no other layer: the layers of the connection, such as the guard of the auth
/// tables, stay), puts back the progress handler of the end below it on the stack of the writer (or removes the handler
/// when there is none) and puts each limit back, also when the owner returns early or panics. Raw SQL uses it with the
/// raw layer and `raw_limits`; a read as a user with the read layer and its own limits (`crate::user_read`).
pub(crate) struct Fence<'c> {
    conn: &'c Connection,
    /// The layer on the authorizer chain of this thread; its drop takes the layer off.
    _layer: authorizer::Pushed,
    /// The end of the statement on the progress handler; its drop puts back the handler of the end below it.
    _stop: Stop<'c>,
    /// Each limit that the fence changed, with the value that it had before.
    limits: Vec<(SqlLimit, i32)>,
}

impl<'c> Fence<'c> {
    /// Pushes `layer` on the authorizer chain, and installs a progress handler that stops a statement at `end` on the
    /// clock of `timer`, and each limit of `limits`. `ends`: the stack of the ends of the writer (`crate::progress`,
    /// G93), on which the end of the statement goes, so that the drop puts back the handler of the end below it. `None`
    /// on a connection with no stack (a reader, the data step of a migration): the drop removes the handler.
    ///
    /// # Errors
    ///
    /// A fatal `storage` error when SQLite refuses a limit (it does not for a valid category): the statement must not
    /// run without it. The limits set before it are put back.
    pub(crate) fn install(
        conn: &'c Connection,
        (end, timer): (Deadline, &Arc<dyn HookTimer>),
        layer: authorizer::Layer,
        limits: &[(SqlLimit, i32)],
        ends: Option<&'c Ends>,
    ) -> Result<Fence<'c>, RawFailure> {
        Fence::build(conn, layer, limits, || match ends {
            Some(ends) => ends.push(conn, (end.at, end.limit), timer),
            None => Stop::alone(conn, end.at, timer, Vec::new()),
        })
    }

    /// The limit of the end that the fence holds: on the stack of the writer, the limit of an earlier end below it.
    fn limit(&self, own: Limit) -> Limit {
        self._stop.limit().unwrap_or(own)
    }

    /// As [`Fence::install`] with no stack; the progress handler also stops the statement when a flag of `flags` is
    /// set. An interrupt that comes when no statement of the connection is active is cleared at the next step
    /// (`sqlite3_step`), so a flag that is set before the first step still stops the statement here.
    ///
    /// # Errors
    ///
    /// As [`Fence::install`].
    pub(crate) fn install_watched(
        conn: &'c Connection,
        (end, timer): (Instant, Arc<dyn HookTimer>),
        layer: authorizer::Layer,
        limits: &[(SqlLimit, i32)],
        flags: Vec<Arc<AtomicBool>>,
    ) -> Result<Fence<'c>, RawFailure> {
        Fence::build(conn, layer, limits, || Stop::alone(conn, end, &timer, flags))
    }

    /// The fence: the layer, the end that `stop` puts on the progress handler, and `limits`.
    fn build(
        conn: &'c Connection,
        layer: authorizer::Layer,
        limits: &[(SqlLimit, i32)],
        stop: impl FnOnce() -> Stop<'c>,
    ) -> Result<Fence<'c>, RawFailure> {
        let layer = authorizer::push(layer);
        authorizer::clear_last_refusal();
        let stop = stop();
        let mut fence = Fence { conn, _layer: layer, _stop: stop, limits: Vec::new() };
        for &(limit, value) in limits {
            let before = conn.set_limit(limit, value).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
            fence.limits.push((limit, before));
        }
        Ok(fence)
    }
}

/// The raw layer of the authorizer chain over `seen`. `auth_triggers`: the triggers of the auth guard of the database
/// (none before the guard is set). `peers`: the scope check of the package of the statement.
fn raw_layer(seen: &Arc<Mutex<Seen>>, auth_triggers: &'static [&'static str], mut peers: Option<PeerCheck>) -> authorizer::Layer {
    let sink = seen.clone();
    Box::new(move |context: &AuthContext<'_>| {
        let mut seen = sink.lock().unwrap_or_else(PoisonError::into_inner);
        seen.actions += 1;
        if let Some(message) = peers.as_mut().and_then(|peers| peers.refusal(context)) {
            seen.not_a_peer.get_or_insert_with(|| message.clone());
            return Err(message);
        }
        if let AuthAction::Insert { table_name } | AuthAction::Update { table_name, .. } = context.action
            && context.accessor.is_none()
            && table_name.eq_ignore_ascii_case(crate::guard::USERS_TABLE)
        {
            seen.writes_users = true;
        }
        judge(context, seen.prepared, auth_triggers).inspect_err(|message| {
            seen.denied.get_or_insert_with(|| message.clone());
        })
    })
}

impl Seen {
    fn lock(seen: &Mutex<Seen>) -> std::sync::MutexGuard<'_, Seen> {
        seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Fence<'_> {
    fn drop(&mut self) {
        // The raw layer leaves the chain with the field `_layer`, and the handler of the end below comes back with the
        // field `_stop`, after this body.
        for (limit, before) in self.limits.drain(..).rev() {
            // SQLite refuses no value that it gave back for a valid category; a failure leaves nothing to do here.
            let _ = self.conn.set_limit(limit, before);
        }
    }
}

/// A raw statement that the authorizer passed, with its values bound. The statement is dropped (finalized) before
/// the fence.
pub(crate) struct Prepared<'c> {
    statement: Statement<'c>,
    limit: Limit,
    /// The flag of a read on a reader that a stop round of the writer sets (spec section 8.10).
    stopped: Option<Arc<AtomicBool>>,
    _fence: Fence<'c>,
}

/// A read on a reader that a stop round of the writer interrupted (spec section 8.10): `server_busy`, not the time-out
/// of the statement. Only a failure that is the interrupt counts: a round that came while no statement ran stops no
/// statement, and a later failure keeps its own cause. `None` when the read was not stopped, and for a statement on
/// the writer (`stopped` is `None`).
pub(crate) fn stopped_read(stopped: Option<&Arc<AtomicBool>>, error: &rusqlite::Error) -> Option<RawFailure> {
    let interrupted = error.sqlite_error_code() == Some(ErrorCode::OperationInterrupted);
    stopped.filter(|flag| interrupted && flag.load(Ordering::SeqCst)).map(|_| RawFailure::Refused(DbError::from(&QueryError::Stopped)))
}

/// The error of a failed prepare. The progress handler runs during a prepare too: a prepare that it stopped is the
/// fatal `hook_timeout` of a stopped step (the time of the transaction is over, so its next request would fail at
/// once). A text longer than SQLite's limit (`max_text` bytes) is `forbidden_sql`. Any other failure (a syntax error,
/// an unknown table) is a `storage` refusal: nothing ran, and the transaction goes on; `detail` gives the text of its
/// cause.
fn prepare_error(error: &rusqlite::Error, limit: Limit, max_text: usize, detail: Detail) -> RawFailure {
    match error.sqlite_error_code() {
        Some(ErrorCode::OperationInterrupted) => {
            tracing::error!(
                event = "hook_timeout",
                limit = limit.as_str(),
                "a raw statement did not end its prepare in time; it is stopped"
            );
            RawFailure::Fatal(WriteError::HookTimeout { limit, op: OpKind::Write })
        }
        Some(ErrorCode::TooBig) => forbidden(format!("the text is longer than {max_text} bytes")),
        _ => refused("storage", format!("the statement cannot be prepared: {}", detail(error)), None),
    }
}

/// How the cause of a failure of SQLite becomes text.
pub(crate) type Detail = fn(&rusqlite::Error) -> String;

/// The whole error with SQLite's codes. rusqlite's text of a prepare error holds the statement (`… in <sql> at offset
/// N`): right for raw SQL, whose text is the text of server code.
pub(crate) fn whole_detail(error: &rusqlite::Error) -> String {
    format!("{error}{}", sqlite_codes(error))
}

/// SQLite's message and codes only, never the statement or an offset into it: for a text that holds more than the text
/// of its caller (the fragments of a read as a user, with their rules and the facts of the user).
pub(crate) fn message_detail(error: &rusqlite::Error) -> String {
    let message = match error {
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        rusqlite::Error::SqliteFailure(failure, message) => message.clone().unwrap_or_else(|| failure.to_string()),
        // Only the name of the variant: the fields of another variant are not read here.
        other => {
            let debug = format!("{other:?}");
            let variant = debug.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap_or_default();
            format!("SQLite failed with the rusqlite error {variant}")
        }
    };
    format!("{message}{}", sqlite_codes(error))
}

/// SQLite's primary and extended code of `error`, for the cause of a `storage` error (empty for an error that is not
/// SQLite's): a failure seen only as `storage` then names its cause.
pub(crate) fn sqlite_codes(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) | rusqlite::Error::SqlInputError { error: failure, .. } => {
            format!(" (SQLite code {}, extended code {})", failure.extended_code & 0xff, failure.extended_code)
        }
        _ => String::new(),
    }
}

/// Prepares `text` under the authorizer and binds `params`. The progress handler stops the statement at `end`.
/// `stopped`: the stop flag of a read on a reader. `ends`: the stack of the ends of the writer, for a statement on the
/// writer inside a request of server code (`Fence::install`).
///
/// The text must hold one statement. `Batch` prepares the first statement (it skips empty statements and comments
/// before it). A second step of `Batch` then prepares at most one more statement of the rest, under the authorizer, and
/// it never runs: the rest must give none, so it can hold only white space, comments and empty statements. This
/// takes two prepares at most, with no recursion (`Connection::prepare` checks the rest by preparing it again and
/// again, one level of recursion for each statement), and rusqlite 0.37 gives no other way to find the end of the
/// first statement: `Batch` keeps its position private, and `Statement` does not give its text.
///
/// # Errors
///
/// `forbidden_sql` for a text longer than [`MAX_SQL_TEXT_BYTES`] or with a NUL byte (SQLite stops at a NUL and
/// ignores the rest), for a refused action, for a text that is not exactly one statement, and for values that do not
/// fit the statement's `?` markers (each marker must be a plain `?`); the errors of `prepare_error`.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the fence; a struct would only rename them")]
pub(crate) fn prepare_raw<'c>(
    conn: &'c Connection,
    text: &str,
    params: &[SqlValue],
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    (stopped, ends): (Option<&Arc<AtomicBool>>, Option<&'c Ends>),
    auth_triggers: &'static [&'static str],
    scope: Option<(&SqlScope, &TriggerMap)>,
) -> Result<Prepared<'c>, RawFailure> {
    if text.len() > MAX_SQL_TEXT_BYTES {
        return Err(forbidden(format!("the text is longer than {MAX_SQL_TEXT_BYTES} bytes")));
    }
    check_text(text, "raw SQL")?;
    // The read of the triggers is a statement of the read: a stop round can interrupt it as it interrupts the raw
    // statement.
    let peers = scope.map(|(scope, triggers)| PeerCheck::new(scope.clone(), "raw SQL", conn, triggers)).transpose().map_err(|error| {
        stopped_read(stopped, &error).unwrap_or_else(|| {
            RawFailure::Fatal(write_storage(format!("the triggers of the database cannot be read: {error}{}", sqlite_codes(&error))))
        })
    })?;
    let seen = Arc::new(Mutex::new(Seen::default()));
    let fence = Fence::install(conn, (end, timer), raw_layer(&seen, auth_triggers, peers), &raw_limits(), ends)?;
    let mut batch = Batch::new(conn, text);
    let first = batch.next();
    // On the stack of the writer an earlier end below, or the CPU limit of the transaction, can end the statement: its
    // stop names that limit. Read after the first prepare, which the stop can end.
    let limit = fence.limit(end.limit);
    let (actions, denied, not_a_peer, writes_users) = {
        let seen = Seen::lock(&seen);
        (seen.actions, seen.denied.clone(), seen.not_a_peer.clone(), seen.writes_users)
    };
    if let Some(message) = not_a_peer {
        return Err(refused("sql_not_a_peer", message, None));
    }
    if let Some(message) = denied {
        return Err(forbidden(message));
    }
    // With the auth guard, a replace of a `users` row would delete the user's private rows through the delete trigger
    // (`recursive_triggers` is on): raw SQL changes a user with an upsert, and removes one with a delete.
    if !auth_triggers.is_empty() && writes_users && has_replace_keyword(text) {
        return Err(forbidden(REPLACE_OF_A_USER));
    }
    let mut statement = first_statement(first, stopped, (limit, MAX_SQL_TEXT_BYTES), whole_detail)?;
    one_statement(&mut batch, actions)?;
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
    // The statement of server code was prepared and checked (`Seen::prepared`).
    Seen::lock(&seen).prepared = true;
    Ok(Prepared { statement, limit, stopped: stopped.cloned(), _fence: fence })
}

/// The checks of a text that SQLite's authorizer cannot make, before its prepare: a NUL byte (SQLite stops at a NUL
/// and ignores the rest) and `VACUUM`. `who` names the caller in the message (`raw SQL`).
///
/// # Errors
///
/// `forbidden_sql` for a NUL byte and for a text whose first keyword is `VACUUM`.
pub(crate) fn check_text(text: &str, who: &str) -> Result<(), RawFailure> {
    if text.contains('\0') {
        return Err(forbidden("the text holds a NUL byte: SQLite would ignore the text after it"));
    }
    // SQLite asks the authorizer nothing about `VACUUM`: `VACUUM INTO f(x)` shows only the call of `f`, and it would copy
    // the database to a file.
    if first_keyword(text).is_some_and(|keyword| keyword.eq_ignore_ascii_case("vacuum")) {
        return Err(forbidden(format!("{who} cannot run VACUUM")));
    }
    Ok(())
}

/// The first statement of a text, from the first step of its `Batch`. `max_text`: the length limit of the text, for the
/// message of SQLite's `TOOBIG`. `detail`: the text of the cause of a `storage` error.
///
/// # Errors
///
/// `forbidden_sql` for no statement and for a refusal of a layer of the connection (the guard of the auth tables, after
/// the layer of the caller allowed the action); `server_busy` for a read that a stop round stopped; the errors of
/// `prepare_error`.
pub(crate) fn first_statement<'c>(
    first: rusqlite::Result<Option<Statement<'c>>>,
    stopped: Option<&Arc<AtomicBool>>,
    (limit, max_text): (Limit, usize),
    detail: Detail,
) -> Result<Statement<'c>, RawFailure> {
    match first {
        Ok(Some(statement)) => Ok(statement),
        Ok(None) => Err(forbidden("one statement for each call: the text has no statement")),
        Err(error) if error.sqlite_error_code() == Some(ErrorCode::AuthorizationForStatementDenied) => {
            Err(forbidden(authorizer::take_last_refusal().unwrap_or_else(|| "the authorizer refused the statement".to_string())))
        }
        Err(error) => Err(stopped_read(stopped, &error).unwrap_or_else(|| prepare_error(&error, limit, max_text, detail))),
    }
}

/// The checks after the first statement of a text: the second step of `batch` must give no statement, and the layer of
/// the caller must have seen `actions` > 0.
///
/// # Errors
///
/// `forbidden_sql` for more after the first statement, and for a statement that the authorizer did not see.
pub(crate) fn one_statement(batch: &mut Batch<'_, '_>, actions: usize) -> Result<(), RawFailure> {
    if !matches!(batch.next(), Ok(None)) {
        return Err(forbidden("one statement for each call: the text has more after its first statement"));
    }
    if actions == 0 {
        // An empty text or a comment has no statement. A connection whose authorizer is not the chain (its layer saw
        // nothing) is refused here too: no statement of server code runs unchecked.
        return Err(forbidden("one statement for each call: the text has no statement that the authorizer can check"));
    }
    Ok(())
}

/// The JSON value of one result column, or `invalid_row` that names the column.
pub(crate) fn json_value(column: &str, value: ValueRef<'_>) -> Result<serde_json::Value, RawFailure> {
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

/// About the bytes of a value in a JSON text, read from SQLite's value before any copy.
pub(crate) fn value_size(value: ValueRef<'_>) -> usize {
    match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.len() + 2,
        _ => 8,
    }
}

/// The error of a failed step: the limit is fatal (`hook_timeout`); a constraint of the table is a refusal of the
/// statement (`conflict` for a key, else `invalid_row`); any other failure of SQLite is fatal (`storage`).
pub(crate) fn step_error(error: rusqlite::Error, limit: Limit) -> RawFailure {
    let rusqlite::Error::SqliteFailure(failure, message) = &error else {
        return RawFailure::Fatal(write_storage(format!("a raw statement failed: {error}")));
    };
    let detail = || message.clone().unwrap_or_else(|| failure.to_string());
    match (failure.code, failure.extended_code) {
        (ErrorCode::OperationInterrupted, _) => {
            tracing::error!(event = "hook_timeout", limit = limit.as_str(), "a raw statement did not end in time; it is stopped");
            RawFailure::Fatal(WriteError::HookTimeout { limit, op: OpKind::Write })
        }
        // SQLite's length limit, which the fence sets to the result bound: the statement stopped and changed nothing
        // (its savepoint and the transaction check of the caller still run).
        (ErrorCode::TooBig, _) => {
            refused("too_many_rows", format!("a value of the statement is larger than {MAX_SQL_RESULT_BYTES} bytes"), None)
        }
        (_, rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE) => {
            refused("conflict", format!("a raw statement broke a key of its table: {}", detail()), None)
        }
        (ErrorCode::ConstraintViolation, _) => {
            refused("invalid_row", format!("a raw statement broke a constraint of its table: {}", detail()), None)
        }
        _ => RawFailure::Fatal(write_storage(format!("a raw statement failed: {error}{}", sqlite_codes(&error)))),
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
        let writes = !self.statement.readonly();
        let mut rows = self.statement.raw_query();
        let mut out = Vec::new();
        let mut bytes = 0_usize;
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                // For a write, what is too large is a row that it stores (or a value on the way to one). No field
                // is known.
                Err(error) if writes && error.sqlite_error_code() == Some(ErrorCode::TooBig) => {
                    let message = format!("a row or a value of the statement is larger than {MAX_STORED_VALUE_BYTES} bytes");
                    return Err(refused("row_too_large", message, None));
                }
                Err(error) => {
                    // The stop of this step can be by the CPU limit of the transaction, which names its own limit.
                    let limit = self._fence.limit(limit);
                    return Err(stopped_read(self.stopped.as_ref(), &error).unwrap_or_else(|| step_error(error, limit)));
                }
            };
            if out.len() == MAX_FIND_ROWS {
                return Err(refused("too_many_rows", format!("the result has more than {MAX_FIND_ROWS} rows"), None));
            }
            let mut object = SqlRow::new();
            for (index, name) in names.iter().enumerate() {
                let value = row.get_ref(index).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
                // Counted before the value is copied.
                bytes = bytes.saturating_add(name.len() + 4 + value_size(value));
                if bytes > MAX_SQL_RESULT_BYTES {
                    return Err(refused("too_many_rows", format!("the result has more than {MAX_SQL_RESULT_BYTES} bytes"), None));
                }
                object.insert(name.clone(), json_value(name, value)?);
            }
            out.push(object);
        }
        Ok(out)
    }
}

/// One raw statement of server code on `conn` with no auth guard: `prepare_raw`, then `run`. With `capture`, each
/// change has the raw mark. `end` is the end of the time of the statement on the clock of `timer`.
///
/// # Errors
///
/// As `prepare_raw` and `Prepared::run`.
#[cfg(test)]
pub(crate) fn run_raw(
    conn: &Connection,
    text: &str,
    params: &[SqlValue],
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    capture: Option<&Capture>,
) -> Result<Vec<SqlRow>, RawFailure> {
    prepare_raw(conn, text, params, end, timer, (None, None), &[], None)?.run(capture)
}

/// One statement of server code on `conn` under the raw layer of the authorizer (no DDL, no `_` table, no `PRAGMA`),
/// with no change capture, no `_seq` stamp and no `_version` raise: a data step of a migration writes as the migration
/// SQL does, and the clients take new snapshots after it. The statement is not in a savepoint of its own: the migration
/// transaction holds it.
///
/// The progress handler stops the statement at `at` on the clock of `timer`: the end of the whole call of the step. The
/// stop is the fatal `hook_timeout` (`Limit::DbTransaction`), and the migration rolls back.
///
/// `scope`: the package of the statement, with the [`TriggerMap`] that the caller keeps beside `conn`.
///
/// # Errors
///
/// The refusals of `prepare_raw` (`forbidden_sql`, and the others of the raw layer) and the failures of `Prepared::run`.
pub fn run_unstamped(
    conn: &Connection,
    text: &str,
    values: &[SqlValue],
    at: Instant,
    timer: &Arc<dyn HookTimer>,
    scope: Option<(&SqlScope, &TriggerMap)>,
) -> Result<Vec<SqlRow>, DbError> {
    let end = Deadline { at, real: at, limit: Limit::DbTransaction, cpu: None };
    prepare_raw(conn, text, values, end, timer, (None, None), &[], scope)
        .and_then(|prepared| prepared.run(None))
        .map_err(RawFailure::into_db_error)
}

/// A raw statement on the writer's open transaction, in a savepoint: the changes of a refused or failed statement
/// are undone and the capture forgets them, so the transaction goes on. After the statement each row that it left
/// in a collection must be one that the change feed can send (`check_new_rows`). A fatal error runs no statement
/// after it: the transaction rolls back as a whole.
///
/// # Errors
///
/// As `prepare_raw` and `Prepared::run`, `invalid_row` of `check_new_rows`, and a fatal `storage` error when the
/// savepoint fails or SQLite ended the transaction.
///
/// `ends`: the stack of the ends of the writer (`crate::progress`): inside a request of server code that of the
/// `Writing` (`TxScope`), for a raw write outside a transaction its own. The end of the statement goes on top, and the
/// end below it is back after the statement. A raw statement on the writer always takes a stack, so that it never
/// clears the handler of a request.
pub(crate) fn raw_on_writer(
    conn: &Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    (text, params, scope): (&str, &[SqlValue], Option<&SqlScope>),
    end: Deadline,
    timer: &Arc<dyn HookTimer>,
    ends: &Ends,
) -> Result<(Vec<SqlRow>, bool), RawFailure> {
    let start = feed.capture.recorded();
    let mut writes = false;
    conn.execute_batch(&format!("SAVEPOINT {SAVEPOINT}")).map_err(|error| RawFailure::Fatal(write_storage(error)))?;
    let triggers = scope.map(|scope| (scope, feed.triggers));
    let result = prepare_raw(conn, text, params, end, timer, (None, Some(ends)), feed.auth_triggers, triggers).and_then(|prepared| {
        writes = !prepared.readonly();
        prepared.run(Some(feed.capture))
    });
    // Over the cap the capture keeps no more rows, so this comes before each read of them.
    feed.capture.check().map_err(RawFailure::Fatal)?;
    let result = result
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
            Ok((rows, writes))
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
    /// The claim of a raw write of a call (`WriteClaim`): taken at the start and at the commit step.
    pub(crate) claim: Option<Arc<WriteClaim>>,
    /// The package of the statement and what it can address; `None` for a statement that is no code of a package.
    pub(crate) scope: Option<SqlScope>,
    pub(crate) span: crate::TraceContext,
    /// The answer: the commit's number (`None` when the statement changed no row, so no commit was made) and the rows.
    pub(crate) reply: Sender<SqlAnswer>,
}

/// The answer of a raw statement of the writer: the commit's number (`None` when no commit was made) and the rows.
pub(crate) type SqlAnswer = Result<(Option<u64>, Vec<SqlRow>), DbError>;

/// Runs one raw statement as its own write transaction: `begin_batch`, `raw_on_writer`, `finish_batch`. Its time ends
/// at the limit of `db.transaction` from its start. Returns the commit's number (`None` when the statement left each
/// row as it was, `has_net_change`: no commit, as an empty batch) and the rows. On an error the transaction rolls back when it is dropped.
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
    let statement = (command.text.as_str(), command.params.as_slice(), command.scope.as_ref());
    let (rows, _) = raw_on_writer(&tx, schema, feed, statement, end, tools.timer, &Ends::default()).map_err(RawFailure::into_db_error)?;
    if !has_net_change(feed) {
        // "No change, no commit", also when the statement left each row as it was: the transaction rolls back when it
        // is dropped.
        return Ok((None, rows));
    }
    // The raw write of server code that an impersonation write caused writes its mark (ruling 3 of the merge of 3a into
    // 1c), after the statement: the raw layer is off the chain, and the mark goes in the auth scope.
    crate::database::origin_mark(&command.origin, tools.marks)
        .and_then(|mark| crate::database::write_mark(&tx, mark, seq, at))
        .map_err(|error| DbError::from(&error))?;
    let actor = crate::audit::AuditActor::of(&command.origin);
    let seq = finish_batch(
        tx,
        feed,
        seq,
        at,
        None,
        crate::database::StoredAnswer::default(),
        Some((end, tools.timer.as_ref(), None)),
        command.claim.as_deref(),
        tools.audit(schema, &actor),
        &command.origin,
        // Raw SQL needs full authority (spec section 6.5).
        crate::session::HookAuthority::Full,
    )
    .map_err(|error| DbError::from(&error))?;
    Ok((Some(seq), rows))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rusqlite::types::Value;

    use super::*;
    use crate::database::SystemTimer;

    fn timer() -> Arc<dyn HookTimer> {
        Arc::new(SystemTimer)
    }

    fn far() -> Deadline {
        Deadline::after(&SystemTimer, Duration::from_secs(3600), Limit::DbTransaction)
    }

    /// The fence of a raw statement (the raw layer and `raw_limits`) on `conn`, ending at `end`.
    fn raw_fence(conn: &Connection, end: Instant) -> Fence<'_> {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let end = Deadline { at: end, real: end, limit: Limit::DbTransaction, cpu: None };
        Fence::install(conn, (end, &timer()), raw_layer(&seen, &[], None), &raw_limits(), None).unwrap()
    }

    fn connection() -> Connection {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE demo_notes (id TEXT PRIMARY KEY, title TEXT)").unwrap();
        conn
    }

    /// The keyword `REPLACE` is found in each form of a replace, and not in a call of `replace(…)`, a text value, a
    /// quoted name or a comment.
    #[test]
    fn the_replace_keyword_is_found_only_as_a_keyword() {
        for text in [
            "REPLACE INTO users VALUES (1)",
            "insert or replace into users values (1)",
            "INSERT OR /* x */ REPLACE INTO users VALUES (1)",
            "UPDATE OR\nREPLACE users SET a = 1",
            "WITH v AS (SELECT 1) REPLACE INTO users SELECT * FROM v",
        ] {
            assert!(has_replace_keyword(text), "{text}");
        }
        for text in [
            "UPDATE users SET name = replace(name, 'a', 'b')",
            "UPDATE users SET name = REPLACE /* call */ (name, 'a', 'b')",
            "UPDATE users SET name = 'replace' WHERE id = 1",
            "UPDATE users SET \"replace\" = 1",
            "INSERT INTO users VALUES (1) -- or replace",
            "INSERT INTO users VALUES (1) ON CONFLICT (id) DO UPDATE SET name = excluded.name",
            "UPDATE users SET name = 'it''s replace'",
        ] {
            assert!(!has_replace_keyword(text), "{text}");
        }
    }

    /// A raw read whose stop flag a round set while no statement ran (spec section 8.10: such a read is not
    /// stopped) keeps the error of its own cause: a syntax error at the prepare and a failed step are not
    /// `server_busy`.
    #[test]
    fn a_raw_read_with_its_stop_flag_set_keeps_its_own_error() {
        let conn = connection();
        let stopped = Arc::new(AtomicBool::new(true));
        let syntax = prepare_raw(&conn, "SELEC 1", &[], far(), &timer(), (Some(&stopped), None), &[], None).map(|_| ()).unwrap_err();
        assert!(matches!(&syntax, RawFailure::Refused(DbError { code: "storage", .. })), "{syntax:?}");
        let step = prepare_raw(&conn, "SELECT json('{') AS j", &[], far(), &timer(), (Some(&stopped), None), &[], None)
            .unwrap()
            .run(None)
            .unwrap_err();
        assert!(matches!(&step, RawFailure::Fatal(WriteError::Storage(_))), "{step:?}");
    }

    /// The cause of a `storage` error names SQLite's primary and extended code, so that a failure seen only as
    /// `storage` names its cause.
    #[test]
    fn a_storage_cause_names_the_codes_of_sqlite() {
        let conn = connection();
        let step =
            prepare_raw(&conn, "SELECT json('{') AS j", &[], far(), &timer(), (None, None), &[], None).unwrap().run(None).unwrap_err();
        let RawFailure::Fatal(WriteError::Storage(cause)) = &step else { panic!("{step:?}") };
        assert!(cause.contains("(SQLite code 1, extended code 1)"), "{cause}");
        let syntax = prepare_raw(&conn, "SELEC 1", &[], far(), &timer(), (None, None), &[], None).map(|_| ()).unwrap_err();
        let RawFailure::Refused(DbError { message, .. }) = &syntax else { panic!("{syntax:?}") };
        assert!(message.contains("(SQLite code 1, extended code 1)"), "{message}");
    }

    /// A stop round that interrupts the read of the triggers (the scope check of a package, before the prepare of the
    /// statement) stops the read: `server_busy`, not `storage`. While a statement of the connection is active, SQLite's
    /// interrupt holds for each statement that starts (`sqlite3_interrupt`), so the read of the triggers meets it.
    #[test]
    fn a_stop_round_during_the_read_of_the_triggers_is_server_busy() {
        let conn = connection();
        let package = PackageName::parse("demo").unwrap();
        let scope = SqlScope { package: package.clone(), access: Arc::new(PackageAccess::single(package)) };
        let triggers = TriggerMap::default();
        let mut active = conn.prepare("SELECT 1 UNION ALL SELECT 2").unwrap();
        let mut rows = active.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        let stopped = Arc::new(AtomicBool::new(true));
        conn.get_interrupt_handle().interrupt();
        let failure = prepare_raw(&conn, "SELECT 1 AS one", &[], far(), &timer(), (Some(&stopped), None), &[], Some((&scope, &triggers)))
            .map(|_| ())
            .unwrap_err();
        assert_eq!(failure, RawFailure::Refused(DbError::from(&QueryError::Stopped)));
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
            let _fence = raw_fence(&conn, Instant::now());
            panic!("a panic while the fence is on");
        }));
        assert!(panicked.is_err());
        conn.execute_batch("CREATE TABLE after_panic (a)").expect("no authorizer after a panic");
        // A deadline that passed: with the handler left on, this statement would be stopped.
        let past = Deadline::after(&SystemTimer, Duration::ZERO, Limit::DbTransaction);
        drop(raw_fence(&conn, past.at));
        assert_eq!(count_to_100000(&conn), Ok(100_000), "no progress handler after the fence");
    }

    /// A statement of many SQLite instructions (many steps of the progress handler): the count of a recursive CTE.
    fn count_to_100000(conn: &Connection) -> Result<i64, Option<ErrorCode>> {
        conn.query_row("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 100000) SELECT count(*) FROM c", [], |r| {
            r.get(0)
        })
        .map_err(|error| error.sqlite_error_code())
    }

    /// A hook timer that only the test moves.
    struct Moved {
        base: Instant,
        by: Mutex<Duration>,
    }

    impl Moved {
        fn new() -> Arc<Moved> {
            Arc::new(Moved { base: Instant::now(), by: Mutex::new(Duration::ZERO) })
        }

        /// The time `seconds` after the start of the timer.
        fn at(&self, seconds: u64) -> Instant {
            self.base + Duration::from_secs(seconds)
        }

        fn set(&self, seconds: u64) {
            *self.by.lock().unwrap() = Duration::from_secs(seconds);
        }
    }

    impl HookTimer for Moved {
        fn now(&self) -> Instant {
            self.base + *self.by.lock().unwrap()
        }

        fn thread_cpu(&self) -> Option<Duration> {
            Some(Duration::ZERO)
        }
    }

    /// On the stack of the writer (G93), the drop of a fence puts back the handler of the end below it, not no handler
    /// and not its own: a statement after a raw statement of a request still stops at the end of the request, and only
    /// there. The request ends at 10 s, the fence at 5 s.
    #[test]
    fn the_drop_of_a_fence_on_the_stack_puts_back_the_handler_below() {
        let conn = connection();
        let moved = Moved::new();
        let timer: Arc<dyn HookTimer> = moved.clone();
        let ends = Ends::default();
        let request = ends.push(&conn, (moved.at(10), Limit::DbTransaction), &timer);
        {
            let seen = Arc::new(Mutex::new(Seen::default()));
            let end = Deadline { at: moved.at(5), real: moved.at(5), limit: Limit::Record, cpu: None };
            let fence = Fence::install(&conn, (end, &timer), raw_layer(&seen, &[], None), &raw_limits(), Some(&ends)).unwrap();
            assert_eq!(fence.limit(Limit::Record), Limit::Record, "the end of the fence is the earlier one");
            assert_eq!(count_to_100000(&conn), Ok(100_000), "no end has passed");
            moved.set(7);
            assert_eq!(count_to_100000(&conn), Err(Some(ErrorCode::OperationInterrupted)), "the handler of the fence is on top");
        }
        assert_eq!(count_to_100000(&conn), Ok(100_000), "the handler of the fence is gone at 7 s");
        assert!(!request.fired());
        moved.set(11);
        assert_eq!(count_to_100000(&conn), Err(Some(ErrorCode::OperationInterrupted)), "the handler of the request is back");
        assert!(request.fired());
        drop(request);
        assert_eq!(count_to_100000(&conn), Ok(100_000), "no handler after the last end");
    }

    /// An end that is pushed on the stack is never later than the end below it (G93): a later inner end takes the end
    /// and the limit of the end below, so the outer end still holds while the inner one is on top.
    #[test]
    fn an_inner_end_is_never_later_than_the_end_below_it() {
        let conn = connection();
        let moved = Moved::new();
        let timer: Arc<dyn HookTimer> = moved.clone();
        let ends = Ends::default();
        let _outer = ends.push(&conn, (moved.at(5), Limit::DbTransaction), &timer);
        let inner = ends.push(&conn, (moved.at(10), Limit::Record), &timer);
        assert_eq!(inner.limit(), Some(Limit::DbTransaction));
        moved.set(7);
        assert_eq!(count_to_100000(&conn), Err(Some(ErrorCode::OperationInterrupted)), "the outer end holds");
        assert!(inner.fired());
        let later = ends.push(&conn, (moved.at(6), Limit::HookWall), &timer);
        assert_eq!(later.limit(), Some(Limit::DbTransaction), "an end at 6 s is later than the end below at 5 s");
        let earlier = ends.push(&conn, (moved.at(3), Limit::Guard), &timer);
        assert_eq!(earlier.limit(), Some(Limit::Guard), "an earlier end keeps its own limit");
    }

    /// A statement that calls only functions of `TOTAL_SQL_FUNCTIONS` gets no barrier: no call of one of them may give
    /// an error, for any value and under the limits of a read.
    #[test]
    fn each_total_function_never_raises() {
        const CAP: usize = 64 * 1024;
        let conn = crate::connection::open_in_memory().unwrap();
        crate::guard::register_scope_function(&conn, crate::guard::ScopeFlag::default()).unwrap();
        crate::guard::register_owner_role_function(&conn, crate::guard::OwnerRole::default()).unwrap();
        crate::guard::register_user_tag_function(&conn).unwrap();
        let _limits = crate::user_read::ReadLimits::install(&conn, CAP).unwrap();
        let values: Vec<Value> = [
            Value::Null,
            Value::Integer(i64::MIN),
            Value::Integer(i64::MAX),
            Value::Integer(-1),
            Value::Integer(0),
            Value::Real(1e308),
            Value::Text("x{".into()),
            Value::Text(r#"{"a":1}"#.into()),
            Value::Blob(vec![0x00, 0xFF]),
            Value::Text("x".repeat(CAP - 16)),
            Value::Text("x".repeat(CAP)),
            Value::Text("now".into()),
            Value::Text("localtime".into()),
            Value::Text("unixepoch".into()),
        ]
        .into();
        assert!(!TOTAL_SQL_FUNCTIONS.is_empty());
        let window_only = ["cume_dist", "dense_rank", "first_value", "last_value", "percent_rank", "rank", "row_number"];
        for name in TOTAL_SQL_FUNCTIONS {
            let mut list = conn.prepare("SELECT DISTINCT narg FROM pragma_function_list WHERE name = ?1").unwrap();
            let listed: Vec<i64> = list.query_map([name], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
            // The `current_*` words are keywords: they take no parentheses.
            let keyword = name.starts_with("current_");
            assert!(!listed.is_empty(), "{name} is no function");
            let over = if window_only.contains(name) { " OVER ()" } else { "" };
            let mut called = 0;
            for arity in 0..=3_u32 {
                if !listed.iter().any(|narg| *narg < 0 || *narg == i64::from(arity)) {
                    continue;
                }
                let marks: Vec<String> = (1..=arity).map(|at| format!("?{at}")).collect();
                let call = if keyword { (*name).to_string() } else { format!("\"{name}\"({})", marks.join(", ")) };
                // A test text: the name is a constant of this file, and each value is bound.
                let call = if keyword { call } else { call.replacen(&format!("\"{name}\""), name, 1) };
                let mut statement = match conn.prepare(&format!("SELECT {call}{over}")) {
                    Ok(statement) => statement,
                    Err(error) => {
                        // `likelihood` refuses a second argument that is no constant, before it reads a row.
                        let text = error.to_string();
                        let refused = text.contains("wrong number of arguments") || text.contains("second argument to likelihood()");
                        assert!(refused, "{call}: {error}");
                        continue;
                    }
                };
                for tuple in 0..values.len().pow(arity) {
                    let bound: Vec<&Value> = (0..arity).map(|at| &values[tuple / values.len().pow(at) % values.len()]).collect();
                    // A window keeps its rows in records, and the record of a value of the whole limit is above the
                    // limit, for any window function. Only a row that passed `WHERE` is in a window.
                    if !over.is_empty() && bound.iter().any(|value| matches!(value, Value::Text(text) if text.len() == CAP)) {
                        continue;
                    }
                    let outcome = statement.query(rusqlite::params_from_iter(bound)).and_then(|mut rows| rows.next().map(drop));
                    assert!(outcome.is_ok(), "{call} with the tuple {tuple}: {outcome:?}");
                    called += 1;
                }
            }
            assert!(called > 0 || *name == "likelihood", "{name} was never called");
        }
    }

    /// Each function of `TOTAL_SQL_FUNCTIONS` is one that a statement may call.
    #[test]
    fn every_total_function_is_allowed() {
        let unknown: Vec<&&str> = TOTAL_SQL_FUNCTIONS.iter().filter(|name| !ALLOWED_SQL_FUNCTIONS.contains(name)).collect();
        assert!(unknown.is_empty(), "{unknown:?}");
    }

    /// Why `upper` and `trim` are not total: their own buffers can pass the length limit of a read.
    #[test]
    fn upper_and_trim_raise_at_the_length_limit() {
        // The length limit of a read is the store limit also for a small call.
        const LIMIT: usize = crate::connection::MAX_STORED_VALUE_BYTES;
        let conn = crate::connection::open_in_memory().unwrap();
        let _limits = crate::user_read::ReadLimits::install(&conn, 64 * 1024).unwrap();
        let long = "x".repeat(LIMIT);
        for text in ["SELECT length(upper(?1))", "SELECT length(lower(?1))", "SELECT length(trim('x', ?1))"] {
            let outcome: rusqlite::Result<i64> = conn.query_row(text, [&long], |row| row.get(0));
            assert!(outcome.is_err(), "{text}: {outcome:?}");
        }
    }

    /// The fence sets each limit of `raw_limits` while it lives, and puts the old value back after a refusal, a
    /// success and a panic; a statement of the server after it is not limited.
    #[test]
    fn the_limits_are_on_only_while_the_fence_lives() {
        let conn = connection();
        let before: Vec<i32> = raw_limits().iter().map(|(limit, _)| conn.limit(*limit).unwrap()).collect();
        assert!(before.iter().zip(raw_limits()).all(|(old, (_, value))| *old > value), "each limit is lower than SQLite's default");
        {
            let _fence = raw_fence(&conn, far().at);
            for (limit, value) in raw_limits() {
                assert_eq!(conn.limit(limit).unwrap(), value, "{limit:?}");
            }
        }
        let now = |conn: &Connection| -> Vec<i32> { raw_limits().iter().map(|(limit, _)| conn.limit(*limit).unwrap()).collect() };
        assert_eq!(now(&conn), before);
        let big = run_raw(&conn, "SELECT randomblob(999999999) AS a", &[], far(), &timer(), None).unwrap_err();
        assert!(matches!(big, RawFailure::Refused(DbError { code: "too_many_rows", .. })), "{big:?}");
        assert_eq!(now(&conn), before, "after a refusal");
        assert_eq!(run_raw(&conn, "SELECT 1 AS one", &[], far(), &timer(), None).unwrap().len(), 1);
        assert_eq!(now(&conn), before, "after a success");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _fence = raw_fence(&conn, far().at);
            panic!("a panic while the fence is on");
        }));
        assert!(panicked.is_err());
        assert_eq!(now(&conn), before, "after a panic");
        let length: i64 =
            conn.query_row("SELECT length(zeroblob(?1))", [i64::try_from(MAX_SQL_RESULT_BYTES).unwrap() * 2], |r| r.get(0)).unwrap();
        assert_eq!(length, i64::try_from(MAX_SQL_RESULT_BYTES).unwrap() * 2, "a server statement is not limited");
    }

    /// A prepare that the progress handler stops is the fatal `hook_timeout` of its limit, as a stopped step; a text
    /// longer than SQLite's limit is `forbidden_sql`; another failure of a prepare is a refusal.
    #[test]
    fn a_stopped_prepare_is_the_hook_timeout_of_its_limit() {
        let failure = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        assert_eq!(
            prepare_error(&failure(rusqlite::ffi::SQLITE_INTERRUPT), Limit::Record, MAX_SQL_TEXT_BYTES, whole_detail),
            RawFailure::Fatal(WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write })
        );
        assert!(matches!(
            prepare_error(&failure(rusqlite::ffi::SQLITE_TOOBIG), Limit::Record, MAX_SQL_TEXT_BYTES, whole_detail),
            RawFailure::Refused(DbError { code: "forbidden_sql", .. })
        ));
        assert!(matches!(
            prepare_error(&failure(rusqlite::ffi::SQLITE_ERROR), Limit::Record, MAX_SQL_TEXT_BYTES, whole_detail),
            RawFailure::Refused(DbError { code: "storage", .. })
        ));
    }

    /// `message_detail` keeps SQLite's message and codes, never the statement or the offset; another rusqlite error is
    /// named by its variant only.
    #[test]
    fn the_message_detail_holds_no_statement() {
        let input = rusqlite::Error::SqlInputError {
            error: rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            msg: "near \"FROM\": syntax error".into(),
            sql: "SELECT FROM (SELECT r.\"owner\" FROM main.\"t\" AS r)".into(),
            offset: 7,
        };
        assert_eq!(message_detail(&input), "near \"FROM\": syntax error (SQLite code 1, extended code 1)");
        assert!(whole_detail(&input).contains("main.\"t\""), "raw SQL keeps the whole text");
        let other = rusqlite::Error::InvalidColumnName("secret".into());
        assert_eq!(message_detail(&other), "SQLite failed with the rusqlite error InvalidColumnName");
    }

    /// A reader connection is opened with `query_only`: a write that came to it by a defect of the routing still
    /// fails there.
    #[test]
    fn a_write_on_a_reader_fails_because_the_reader_is_query_only() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = crate::Database::open(
            dir.path(),
            Schema::default(),
            crate::Options { durability: crate::Durability::Off, ..crate::Options::default() },
        )
        .unwrap();
        db.with_writer(|conn| conn.execute_batch("CREATE TABLE demo_notes (id TEXT PRIMARY KEY, title TEXT)")).unwrap().unwrap();
        let failure = db
            .with_reader(|conn| Ok(run_raw(conn, "INSERT INTO demo_notes (id, title) VALUES ('a', 'b')", &[], far(), &timer(), None)))
            .unwrap()
            .unwrap_err();
        assert!(matches!(&failure, RawFailure::Fatal(WriteError::Storage(text)) if text.contains("readonly")), "{failure:?}");
    }
}
