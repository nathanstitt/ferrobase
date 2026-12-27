//! The guard of the auth tables (part 1c, spec 5.5, ruling R-c): a layer of the SQLite authorizer chain
//! ([`crate::authorizer`]) that, outside the auth scope, refuses an update of the guarded columns of `users` and each
//! use of a private auth table, and the SQL function `ferrobase_auth_scope()` that the insert trigger of `users` reads.
//!
//! The guard is one layer of the connection in the chain, never the whole authorizer: the raw layer of a statement of
//! server code (part 3a) stays on the chain with it, and an action passes only when both allow it.
//!
//! The auth scope is a flag of one connection. Only [`crate::Database::system_write`] and
//! [`crate::Database::auth_read`] set it, for the time of their work; a value of `InScope` clears it on drop, also
//! when the work panics.
use std::{
    fmt,
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use rusqlite::{
    Connection, ErrorCode, ffi,
    functions::FunctionFlags,
    hooks::{AuthAction, AuthContext},
};

/// The name of the SQL function that gives 1 inside the auth scope and 0 outside it.
pub const AUTH_SCOPE_FUNCTION: &str = "ferrobase_auth_scope";

/// The name of the SQL function that gives the owner role of the last-owner triggers, or NULL when the rule is off
/// ([`crate::Database::set_owner_role`]).
pub const OWNER_ROLE_FUNCTION: &str = "ferrobase_owner_role";

/// The name of the SQL function that gives a new user tag: 16 random bytes of the operating system, in hex. The auth
/// trigger that makes the tag of a new `users` row calls it.
pub const USER_TAG_FUNCTION: &str = "ferrobase_user_tag";

/// The table whose columns [`AuthGuard::users_columns`] names.
pub const USERS_TABLE: &str = "users";

/// What only the auth scope can use. The auth crate gives it one time, through [`crate::Database::guard_auth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthGuard {
    /// The private tables: outside the scope, no statement reads, writes, makes, changes or drops one.
    pub private_tables: &'static [&'static str],
    /// The columns of `users` that no `UPDATE` outside the scope sets.
    pub users_columns: &'static [&'static str],
    /// The private table that the triggers of [`AuthGuard::triggers`] fill, and that the writer empties after each
    /// write path (ruling R-f).
    pub changes_table: &'static str,
    /// The other private tables that a statement of a listed trigger may insert into outside the scope.
    pub trigger_insert_tables: &'static [&'static str],
    /// The private table of the commit marks of impersonation (part 1c, spec 21): a marked write batch writes one row
    /// (`seq`, `session`, `actor`, `user`, `at`) in its transaction, in the auth scope.
    pub marks_table: &'static str,
    /// The triggers of the auth crate. A statement of one of them may insert into `changes_table`, and read, update and
    /// delete rows of a private table, also outside the scope. No statement outside the scope makes or drops a trigger
    /// of this name.
    pub triggers: &'static [&'static str],
    /// The tables other than `users` and the private tables that hold a trigger of [`AuthGuard::triggers`] (the core
    /// tables `app_passwords` and `user_groups`). Outside the scope no statement drops, renames or alters one, or makes a
    /// trigger on one: a drop fires no delete trigger, a rebuild drops the trigger, and another trigger can make a delete a
    /// no-op. Their rows stay open to the normal writes. No statement outside the scope makes a temp table or a view with the
    /// name of one: an unqualified name on the writer would then find that object first.
    pub trigger_tables: &'static [&'static str],
    /// The columns (table, column) of the tables of [`AuthGuard::trigger_tables`] that a listed trigger matches rows
    /// by: no `UPDATE` outside the scope sets one. A row whose key changed would leave the private row of the old key
    /// with no row to delete.
    pub trigger_columns: &'static [(&'static str, &'static str)],
}

/// What the guard refused. It holds no value. SQLite's own text (`not authorized`) names no column, so [`explain`]
/// builds the message from this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    /// A use of a table: a read, a write or a schema change; with the column for an update or a read of one column.
    Table {
        /// The table.
        table: String,
        /// The column, for an update or a read of one column.
        column: Option<String>,
    },
    /// A pragma that is not on the list of the reads that the server needs.
    Pragma {
        /// The name of the pragma.
        name: String,
    },
    /// A new object (a view) with the name of a trigger of the auth crate: its reads would pass as the trigger's. Or a
    /// drop of that trigger.
    Name {
        /// The name.
        name: String,
    },
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Denied::Table { table, column: Some(column) } => {
                write!(f, "the auth guard refuses the use of {table}.{column}: only the auth crate can use it")
            }
            Denied::Table { table, column: None } => {
                write!(f, "the auth guard refuses the use of the table {table}: only the auth crate can use it")
            }
            Denied::Pragma { name } => {
                write!(f, "the auth guard refuses the pragma {name}: outside the auth crate a pragma can only read a value")
            }
            Denied::Name { name } => write!(f, "the auth guard refuses an object named {name}: the auth crate has a trigger of that name"),
        }
    }
}

/// The pragmas that server code may run outside the auth scope with an argument: each reads the shape of a table or
/// an index, whose name is the argument, and changes nothing.
const SHAPE_PRAGMAS: &[&str] =
    &["table_info", "table_xinfo", "table_list", "index_list", "index_info", "index_xinfo", "foreign_key_list", "foreign_key_check"];

/// The pragmas that server code may run outside the auth scope with no value: each reads a value, and the writer reads
/// some of them after each `with_writer` closure. With a value each would change the connection.
const READ_PRAGMAS: &[&str] = &[
    "recursive_triggers",
    "foreign_keys",
    "synchronous",
    "journal_mode",
    "query_only",
    "compile_options",
    "data_version",
    "user_version",
    "schema_version",
    "application_id",
    "page_size",
    "page_count",
    "freelist_count",
    "encoding",
    "busy_timeout",
    // The virtual table modules of the connection: a read as a user reads them before its read layer is on, so its scan
    // refuses their names (plan user-sql-read). It has no value form.
    "module_list",
];

/// True for a pragma that reads only, by the two lists. The name can have a schema (`main.table_info`).
fn read_only_pragma(name: &str, value: Option<&str>) -> bool {
    let name = name.to_ascii_lowercase();
    SHAPE_PRAGMAS.contains(&name.as_str()) || (value.is_none() && READ_PRAGMAS.contains(&name.as_str()))
}

/// The owner role of the last-owner triggers of the auth crate (plan mail-1b, ruling R19): the role whose last
/// enabled, accepted user no write may take away; `None` turns the rule off. The writer's SQL function
/// [`OWNER_ROLE_FUNCTION`] reads it at each call, so a change takes effect at the next statement. A reader has its own
/// cell that stays `None`: a reader runs no write, so it fires no trigger.
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnerRole(Arc<RwLock<Option<String>>>);

impl OwnerRole {
    pub(crate) fn set(&self, role: Option<String>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = role;
    }

    fn get(&self) -> Option<String> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Adds the function `ferrobase_owner_role()` to `conn`: the role of `role`, or NULL when it is `None`. It is not
/// deterministic: the value changes with the settings.
pub(crate) fn register_owner_role_function(conn: &Connection, role: OwnerRole) -> rusqlite::Result<()> {
    conn.create_scalar_function(OWNER_ROLE_FUNCTION, 0, FunctionFlags::SQLITE_UTF8, move |_| Ok(role.get()))
}

/// The auth scope of one connection.
#[derive(Debug, Clone, Default)]
pub(crate) struct ScopeFlag(Arc<AtomicBool>);

impl ScopeFlag {
    pub(crate) fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Sets the scope until the value is dropped; then the scope is as it was before.
    pub(crate) fn enter(&self) -> InScope {
        let before = self.0.swap(true, Ordering::SeqCst);
        InScope { flag: self.0.clone(), before }
    }

    /// Clears the scope until the value is dropped; then the scope is as it was before. A stage of a system write that
    /// runs code of packages (the offboard of a user delete) uses it, so that the guard holds for that code.
    pub(crate) fn leave(&self) -> InScope {
        let before = self.0.swap(false, Ordering::SeqCst);
        InScope { flag: self.0.clone(), before }
    }
}

/// The auth scope of a connection, set (or cleared, [`ScopeFlag::leave`]) while this value lives.
#[derive(Debug)]
pub(crate) struct InScope {
    flag: Arc<AtomicBool>,
    before: bool,
}

impl Drop for InScope {
    fn drop(&mut self) {
        self.flag.store(self.before, Ordering::SeqCst);
    }
}

/// The table that holds the counters of `AUTOINCREMENT`.
const SEQUENCE_TABLE: &str = "sqlite_sequence";

/// True when `names` holds `name` in any ASCII letter case: SQLite takes `"_CREDENTIALS"` as `_credentials`.
fn any_name(names: &[&str], name: &str) -> bool {
    names.iter().any(|listed| listed.eq_ignore_ascii_case(name))
}

/// A refusal of a use of `table`. An empty column (the read of `count(*)`) names the table alone.
fn denied(table: &str, column: Option<&str>) -> Result<(), Denied> {
    Err(Denied::Table { table: table.to_owned(), column: column.filter(|column| !column.is_empty()).map(str::to_owned) })
}

/// The decision of the guard for one authorizer call. `Ok` lets the action pass. The guard protects against the
/// runtime (server code, rules, clients); migrations and `install` are trusted code and run before it is set.
///
/// Outside the scope it refuses:
/// - an `UPDATE` of `users.id` (ids do not change) or of a column of [`AuthGuard::users_columns`];
/// - a read, insert, update or delete of a private table, but for the statements of the listed triggers (their insert
///   into the changes table and into [`AuthGuard::trigger_insert_tables`], and their read, update and delete of private
///   rows when a user goes: the update erases the refresh secrets of the user's sessions, review of Task 10, item 1).
///   The accessor is taken only for a listed name, and no view can have such a name: a view with one is refused here,
///   and `install` refuses a database that has one;
/// - a write of the `AUTOINCREMENT` counters (`sqlite_sequence`): no private table has one, and the counter of an app
///   table is not server code's to set;
/// - each schema change of `users` or of a private table: alter, rename, drop, and each index or trigger on it (a
///   trigger on `users` with any name), and a view with the name of a listed trigger;
/// - a drop of a listed trigger, and a drop, rename or alter of a table of [`AuthGuard::trigger_tables`], a new
///   trigger on one, and a temp table or a view with the name of one;
/// - an `UPDATE` of a column of [`AuthGuard::trigger_columns`];
/// - each pragma that is not a read on the lists of this module.
///
/// In the scope it lets each action pass for a direct statement (no accessor) and for a listed trigger. A statement of
/// any other trigger (a trigger of the app that a system write sets off, for example through a foreign key action) is
/// decided as outside the scope, and it also cannot insert, update or delete a row of `users` (review of Task 7,
/// item 1).
///
/// Each name compare ignores ASCII case, as SQLite's names do (review of Task 7, item 2).
pub(crate) fn decide(guard: &AuthGuard, in_scope: bool, context: &AuthContext<'_>) -> Result<(), Denied> {
    let listed = |name: &str| any_name(guard.triggers, name);
    let listed_trigger = context.accessor.is_some_and(listed);
    let app_trigger = context.accessor.is_some() && !listed_trigger;
    if in_scope && !app_trigger {
        return Ok(());
    }
    let users = |table: &str| table.eq_ignore_ascii_case(USERS_TABLE);
    let private = |table: &str| any_name(guard.private_tables, table);
    let guarded = |table: &str| users(table) || private(table);
    let sequence = |table: &str| table.eq_ignore_ascii_case(SEQUENCE_TABLE);
    match context.action {
        AuthAction::Insert { table_name } | AuthAction::Delete { table_name } | AuthAction::Update { table_name, .. }
            if in_scope && users(table_name) =>
        {
            denied(table_name, None)
        }
        AuthAction::Update { table_name, column_name }
            if users(table_name) && (column_name.eq_ignore_ascii_case("id") || any_name(guard.users_columns, column_name)) =>
        {
            denied(table_name, Some(column_name))
        }
        // The key of a row that a listed trigger matches its private row by (plan dav-1a, Task 2, review R2-1).
        AuthAction::Update { table_name, column_name }
            if guard
                .trigger_columns
                .iter()
                .any(|(table, column)| table.eq_ignore_ascii_case(table_name) && column.eq_ignore_ascii_case(column_name)) =>
        {
            denied(table_name, Some(column_name))
        }
        // An object that would take the name of a table of a listed trigger for an unqualified statement (review R2-2).
        AuthAction::CreateTable { table_name }
        | AuthAction::CreateTempTable { table_name }
        | AuthAction::CreateView { view_name: table_name, .. }
        | AuthAction::CreateTempView { view_name: table_name, .. }
            if any_name(guard.trigger_tables, table_name) =>
        {
            denied(table_name, None)
        }
        AuthAction::Insert { table_name } | AuthAction::Delete { table_name } if sequence(table_name) => denied(table_name, None),
        AuthAction::Update { table_name, .. } if sequence(table_name) => denied(table_name, None),
        AuthAction::Insert { table_name } if private(table_name) => {
            let filled = table_name.eq_ignore_ascii_case(guard.changes_table) || any_name(guard.trigger_insert_tables, table_name);
            if listed_trigger && filled { Ok(()) } else { denied(table_name, None) }
        }
        AuthAction::Read { table_name, column_name } if private(table_name) => {
            if listed_trigger {
                Ok(())
            } else {
                denied(table_name, Some(column_name))
            }
        }
        AuthAction::Delete { table_name } if private(table_name) => {
            if listed_trigger {
                Ok(())
            } else {
                denied(table_name, None)
            }
        }
        AuthAction::Update { table_name, column_name } if private(table_name) => {
            if listed_trigger {
                Ok(())
            } else {
                denied(table_name, Some(column_name))
            }
        }
        AuthAction::CreateTable { table_name }
        | AuthAction::CreateTempTable { table_name }
        | AuthAction::Analyze { table_name }
        | AuthAction::CreateVtable { table_name, .. }
        | AuthAction::DropVtable { table_name, .. }
            if private(table_name) =>
        {
            denied(table_name, None)
        }
        AuthAction::DropTable { table_name }
        | AuthAction::DropTempTable { table_name }
        | AuthAction::AlterTable { table_name, .. }
        | AuthAction::CreateIndex { table_name, .. }
        | AuthAction::CreateTempIndex { table_name, .. }
        | AuthAction::DropIndex { table_name, .. }
        | AuthAction::DropTempIndex { table_name, .. }
        | AuthAction::CreateTrigger { table_name, .. }
        | AuthAction::CreateTempTrigger { table_name, .. }
        | AuthAction::DropTrigger { table_name, .. }
        | AuthAction::DropTempTrigger { table_name, .. }
            if guarded(table_name) =>
        {
            denied(table_name, None)
        }
        // A table that holds a listed trigger (plan dav-1a, Task 2, review I1): a drop fires no delete trigger, a rename
        // or a rebuild can take the trigger away, and another trigger can make a delete a no-op (`RAISE(IGNORE)`). Its
        // rows and its indexes stay open.
        AuthAction::DropTable { table_name }
        | AuthAction::DropTempTable { table_name }
        | AuthAction::AlterTable { table_name, .. }
        | AuthAction::CreateTrigger { table_name, .. }
        | AuthAction::CreateTempTrigger { table_name, .. }
            if any_name(guard.trigger_tables, table_name) =>
        {
            denied(table_name, None)
        }
        AuthAction::DropTrigger { trigger_name: name, .. } | AuthAction::DropTempTrigger { trigger_name: name, .. } if listed(name) => {
            Err(Denied::Name { name: name.to_owned() })
        }
        AuthAction::CreateTrigger { trigger_name: name, .. }
        | AuthAction::CreateTempTrigger { trigger_name: name, .. }
        | AuthAction::CreateView { view_name: name, .. }
        | AuthAction::CreateTempView { view_name: name, .. }
            if listed(name) =>
        {
            Err(Denied::Name { name: name.to_owned() })
        }
        AuthAction::Pragma { pragma_name, pragma_value } if !read_only_pragma(pragma_name, pragma_value) => {
            Err(Denied::Pragma { name: pragma_name.to_owned() })
        }
        _ => Ok(()),
    }
}

/// Sets the authorizer chain of `conn` ([`crate::authorizer::install`]) with the guard as its one layer of the
/// connection, with the scope `scope`; with no guard, the chain with no layer of the connection. The layers of a
/// statement (the raw layer of server code) are not touched. A refusal of the guard is the chain's last refusal of the
/// thread, as a refusal of the raw layer is: [`explain`] reads it.
pub(crate) fn install_chain(conn: &Connection, guard: Option<AuthGuard>, scope: &ScopeFlag) {
    let layers: Vec<crate::authorizer::Layer> = match guard {
        Some(guard) => {
            let scope = scope.clone();
            vec![Box::new(move |context: &AuthContext<'_>| decide(&guard, scope.get(), context).map_err(|refused| refused.to_string()))]
        }
        None => Vec::new(),
    };
    crate::authorizer::install(conn, layers);
}

/// Adds the function `ferrobase_auth_scope()` to `conn`: 1 while `scope` is set, else 0. It is not deterministic: the
/// value changes with the scope.
pub(crate) fn register_scope_function(conn: &Connection, scope: ScopeFlag) -> rusqlite::Result<()> {
    conn.create_scalar_function(AUTH_SCOPE_FUNCTION, 0, FunctionFlags::SQLITE_UTF8, move |_| Ok(i64::from(scope.get())))
}

/// Adds the function `ferrobase_user_tag()` to `conn`. It fails when the operating system gives no random bytes, so no
/// user row is made without a tag.
pub(crate) fn register_user_tag_function(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(USER_TAG_FUNCTION, 0, FunctionFlags::SQLITE_UTF8, |_| {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))?;
        Ok(format!("{:032x}", u128::from_be_bytes(random)))
    })
}

/// The error of a statement that the authorizer chain refused (the guard, or another layer), with the message of the
/// refusal, which names the table and the column and no value; any other error as it is. Call it on the thread that
/// prepared the statement, right after the error: it takes the chain's last refusal of the thread
/// ([`crate::authorizer::take_last_refusal`]).
#[must_use]
pub fn explain(error: rusqlite::Error) -> rusqlite::Error {
    if error.sqlite_error_code() != Some(ErrorCode::AuthorizationForStatementDenied) {
        return error;
    }
    match crate::authorizer::take_last_refusal() {
        Some(refused) => rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_AUTH), Some(refused)),
        None => error,
    }
}
