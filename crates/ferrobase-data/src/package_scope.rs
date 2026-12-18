//! The SQL of a Rust package (plan 4b, ruling 11): [`PackageDb`] runs the statements of one package on the database, and
//! [`PackageScope`] judges them. A statement of the package reaches its own private tables, the tables of core, and the
//! collection tables of the packages that it can address; it reaches no other `_` table, and it changes no schema.
//!
//! The judge is a statement layer of the authorizer ([`crate::authorizer::push`]) that lives while the work of the
//! package runs. It judges only the actions of the top statement: a statement that a trigger runs (`accessor` is
//! `Some`) belongs to the schema, which the migrations of the package and of core made (fact B1 of the plan).
//!
//! `PackageDb` runs outside the auth scope: a package cannot read a private column of `users` and cannot write a
//! column that only auth may write. Package boundaries are hygiene, not a security boundary: the binary links the
//! package, and the layer stops a mistake, not an attack.
//!
//! `PackageDb::read` and `PackageDb::write` block the calling thread. An async caller runs them in
//! `tokio::task::spawn_blocking`.
use std::{collections::BTreeSet, sync::Arc};

use rusqlite::{
    Connection,
    hooks::{AuthAction, AuthContext},
};

use crate::{
    authority::Authority,
    authorizer,
    database::{CommitMark, Database, Op, QueryError, WriteError, storage},
    expr::Expr,
    names::{CollectionName, PackageName, RowId},
    packages::PackageAccess,
    scalar::{Row, User},
    session::{Origin, Written},
};

/// What the SQL of one Rust package can reach (ruling 11).
#[derive(Debug, Clone)]
pub struct PackageScope {
    /// The package.
    pub package: PackageName,
    /// Its declared private tables, lower case.
    pub private_tables: BTreeSet<String>,
    /// The installed packages and what each can address.
    pub access: Arc<PackageAccess>,
}

/// The prefix of the message of each refusal, and the code of its error.
const CODE: &str = "package_scope";

impl PackageScope {
    /// The decision for one action: `Ok` lets it pass; `Err` is the message of the refusal, which names the action and
    /// the table and never a value of the statement.
    fn judge(&self, context: &AuthContext<'_>) -> Result<(), String> {
        if context.accessor.is_some() {
            return Ok(());
        }
        match context.action {
            AuthAction::Read { table_name, .. }
            | AuthAction::Insert { table_name }
            | AuthAction::Update { table_name, .. }
            | AuthAction::Delete { table_name } => self.judge_table(table_name),
            AuthAction::Pragma { pragma_name, pragma_value } if !read_only_pragma(pragma_name, pragma_value) => {
                Err(format!("{CODE}: the package {} cannot run PRAGMA {pragma_name}", self.package))
            }
            AuthAction::CreateIndex { .. }
            | AuthAction::CreateTable { .. }
            | AuthAction::CreateTempIndex { .. }
            | AuthAction::CreateTempTable { .. }
            | AuthAction::CreateTempTrigger { .. }
            | AuthAction::CreateTempView { .. }
            | AuthAction::CreateTrigger { .. }
            | AuthAction::CreateView { .. }
            | AuthAction::CreateVtable { .. }
            | AuthAction::DropIndex { .. }
            | AuthAction::DropTable { .. }
            | AuthAction::DropTempIndex { .. }
            | AuthAction::DropTempTable { .. }
            | AuthAction::DropTempTrigger { .. }
            | AuthAction::DropTempView { .. }
            | AuthAction::DropTrigger { .. }
            | AuthAction::DropView { .. }
            | AuthAction::DropVtable { .. }
            | AuthAction::AlterTable { .. }
            | AuthAction::Reindex { .. }
            | AuthAction::Analyze { .. }
            | AuthAction::Attach { .. }
            | AuthAction::Detach { .. } => {
                Err(format!("{CODE}: the package {} cannot change the schema; it changes its tables in its migrations", self.package))
            }
            // The writer owns the transaction: a package that ends it commits a part of the batch with no sequence number.
            AuthAction::Transaction { .. } | AuthAction::Savepoint { .. } => {
                Err(format!("{CODE}: the package {} cannot begin, end or nest a transaction", self.package))
            }
            _ => Ok(()),
        }
    }

    /// The decision for a read or a write of `table`.
    fn judge_table(&self, table: &str) -> Result<(), String> {
        let lower = table.to_ascii_lowercase();
        let allowed = if lower.starts_with('_') && !lower.contains(':') {
            self.private_tables.contains(&lower)
        } else {
            self.access.can_address(&self.package, self.access.owner_of(&lower))
        };
        if allowed { Ok(()) } else { Err(format!("{CODE}: the package {} cannot read or write the table {table}", self.package)) }
    }
}

/// True for a pragma that only reads: the shape of a table, a check of the file, or a value with no argument. The
/// engine runs some of them itself (FTS5 reads `data_version` while a write of a searchable collection runs).
fn read_only_pragma(name: &str, value: Option<&str>) -> bool {
    const SHAPE: &[&str] =
        &["table_info", "table_xinfo", "table_list", "index_list", "index_info", "index_xinfo", "foreign_key_list", "foreign_key_check"];
    const CHECK: &[&str] = &["quick_check", "integrity_check"];
    const VALUE: &[&str] = &["data_version", "user_version", "schema_version", "recursive_triggers", "foreign_keys", "query_only"];
    let name = name.to_ascii_lowercase();
    SHAPE.contains(&name.as_str()) || CHECK.contains(&name.as_str()) || (value.is_none() && VALUE.contains(&name.as_str()))
}

/// What the work of a package gave: its own failure, or the refusal of the scope.
enum Scoped<E> {
    Refused(String),
    Failed(E),
}

impl PackageScope {
    /// Runs `work` with the layer of the scope on the stack of this thread. A refusal wins over the result of `work`: a
    /// package that ignores the error of a refused statement does not get its write.
    fn run<T, E>(self: &Arc<Self>, conn: &Connection, work: impl FnOnce() -> Result<T, E>) -> Result<T, Scoped<E>> {
        // A statement that an earlier run prepared is not judged again, so each run prepares its own.
        conn.flush_prepared_statement_cache();
        authorizer::clear_last_refusal();
        let scope = self.clone();
        let _pushed = authorizer::push(Box::new(move |context| scope.judge(context)));
        let result = work();
        conn.flush_prepared_statement_cache();
        match (authorizer::take_last_refusal(), result) {
            (Some(message), _) => Err(Scoped::Refused(message)),
            (None, Ok(value)) => Ok(value),
            (None, Err(failure)) => Err(Scoped::Failed(failure)),
        }
    }
}

/// The text of a refusal, with the code in front when the refusing layer is not this one (the guard of the auth tables).
fn refusal_text(message: String) -> String {
    if message.starts_with(CODE) { message } else { format!("{CODE}: {message}") }
}

/// The database as a Rust package sees it.
#[derive(Clone)]
pub struct PackageDb {
    database: Arc<Database>,
    scope: Arc<PackageScope>,
}

impl PackageDb {
    /// The database `database` as the package of `scope` sees it.
    #[must_use]
    pub fn new(database: Arc<Database>, scope: PackageScope) -> PackageDb {
        PackageDb { database, scope: Arc::new(scope) }
    }

    /// A read in the scope of the package.
    ///
    /// # Errors
    /// `QueryError` of the read; a refused statement gives the code `package_scope`.
    pub fn read<T: Send + 'static>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static) -> Result<T, QueryError> {
        let scope = self.scope.clone();
        self.database.with_reader(move |conn| match scope.run(conn, || work(conn)) {
            Ok(value) => Ok(value),
            Err(Scoped::Refused(message)) => Err(QueryError::PackageScope(refusal_text(message))),
            Err(Scoped::Failed(error)) => Err(storage(error)),
        })
    }

    /// A write in the scope of the package (a system write: no rules, no hooks; change capture on).
    ///
    /// # Errors
    /// `WriteError` of the write; a refused statement gives the code `package_scope`.
    pub fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<T, WriteError> {
        let scope = self.scope.clone();
        // The layer is pushed inside the closure, which runs on the writer: the capture of the writer is not judged.
        let (_, value) = self.database.package_write(move |tx| scope.write_in(tx, work))?;
        Ok(value)
    }

    /// [`PackageDb::write`] that also gives the sequence of the commit (the call of a function records it, so that the
    /// answer waits until the hub has sent the commit). `None` when the writer gave no sequence (0: nothing was ever
    /// committed).
    ///
    /// # Errors
    /// As [`PackageDb::write`].
    pub fn write_with_seq<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(Option<u64>, T), WriteError> {
        let scope = self.scope.clone();
        let (seq, value) = self.database.package_write(move |tx| scope.write_in(tx, work))?;
        Ok(((seq != 0).then_some(seq), value))
    }

    /// True when the package may not name `collection`: it is installed, and it is not this package, a peer of it or the
    /// core (the same rule as a hook of the table). A collection that is not installed is not refused here: the read or the
    /// write says `unknown_collection`.
    #[must_use]
    pub fn refuses_collection(&self, collection: &CollectionName) -> bool {
        let access = &self.scope.access;
        collection.package().is_some_and(|owner| access.is_installed(owner.as_str()))
            && !access.can_address(&self.scope.package, collection.package())
    }

    /// One row as `user` sees it: the read rule and the field read rules of `user` hold. It is the read of the caller of a
    /// function (`RustCall::db`). Blocking.
    ///
    /// # Errors
    /// `QueryError` of the read.
    pub fn get_for_user(&self, user: &User, collection: &CollectionName, id: &RowId) -> Result<Option<Row>, QueryError> {
        self.database.get_record(&Authority::User(user.clone()), collection, id)
    }

    /// The rows of `collection` that match `filter` and that `user` may read. Blocking.
    ///
    /// # Errors
    /// `QueryError` of the read.
    pub fn find_for_user(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>) -> Result<Vec<Row>, QueryError> {
        self.database.find_records(&Authority::User(user.clone()), collection, filter, &[], None)
    }

    /// A write that `user` makes: the rules of `user` hold, as for a client write. `origin` names the request and
    /// `mark` is the impersonation mark of the session of `user`. It is the write of the caller of a function
    /// (`RustCall::db`). Blocking.
    ///
    /// # Errors
    /// `WriteError` of the write.
    pub fn write_for_user(&self, user: &User, origin: Origin, ops: Vec<Op>, mark: Option<CommitMark>) -> Result<Written, WriteError> {
        self.database.write_keyed_marked_with(&Authority::User(user.clone()), origin, None, ops, None, mark)
    }

    /// The scope of the package: [`Database::seed_put`] takes it to push the layer around the work of a seed.
    #[must_use]
    pub fn scope(&self) -> PackageScope {
        (*self.scope).clone()
    }
}

impl PackageScope {
    /// Runs `work` in `tx` with the layer of this scope pushed (on the writer thread). A refusal of the layer gives
    /// `WriteError::PackageScope`, also when `work` ignored the error of the refused statement.
    pub(crate) fn write_in<T>(
        self: &Arc<Self>,
        tx: &rusqlite::Transaction<'_>,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError>,
    ) -> Result<T, WriteError> {
        match self.run(tx, || work(tx)) {
            Ok(value) => Ok(value),
            Err(Scoped::Refused(message)) => Err(WriteError::PackageScope(refusal_text(message))),
            Err(Scoped::Failed(error)) => Err(error),
        }
    }
}
