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
    database::{Clock, CommitMark, Database, Op, QueryError, WriteClaim, WriteError, storage},
    expr::Expr,
    names::{CollectionName, PackageName, RowId},
    packages::PackageAccess,
    scalar::{Row, User},
    session::{Origin, ServerCode, Written},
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
    /// With `reach` [`Reach::Private`], a table that is not a private table of the package is refused too.
    fn judge(&self, context: &AuthContext<'_>, reach: Reach) -> Result<(), String> {
        if context.accessor.is_some() {
            return Ok(());
        }
        match context.action {
            AuthAction::Read { table_name, .. } => self.judge_table(table_name, reach, false),
            AuthAction::Insert { table_name } | AuthAction::Update { table_name, .. } | AuthAction::Delete { table_name } => {
                self.judge_table(table_name, reach, true)
            }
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

    /// The decision for a read or a write (`writes`) of `table`. The audit log is a table of core that a package reads and
    /// never writes (design 4.4). Load-bearing second line: the layer of the connection (`audit::read_only_layer`)
    /// refuses the same write, and this check holds if a later change of that layer misses a case. Keep both.
    fn judge_table(&self, table: &str, reach: Reach, writes: bool) -> Result<(), String> {
        let lower = table.to_ascii_lowercase();
        if writes && lower == crate::audit::AUDIT_COLLECTION {
            return Err(crate::audit::READ_ONLY_MESSAGE.to_string());
        }
        let private = lower.starts_with('_') && !lower.contains(':');
        let allowed = match (private, reach) {
            (true, _) => self.private_tables.contains(&lower),
            (false, Reach::Addressable) => self.access.can_address(&self.package, self.access.owner_of(&lower)),
            // A raw statement on a collection in the step of a user write would skip the rules and the hooks of that write.
            (false, Reach::Private) => false,
        };
        if allowed { Ok(()) } else { Err(format!("{CODE}: the package {} cannot read or write the table {table}", self.package)) }
    }
}

/// The tables that a statement of the package may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The private tables of the package, its own collections, those of its peers and those of the core
    /// (`PackageDb::read`, `PackageDb::write`).
    Addressable,
    /// The private tables of the package only (`PackageDb::scoped`).
    Private,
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
    fn run<T, E>(self: &Arc<Self>, conn: &Connection, reach: Reach, work: impl FnOnce() -> Result<T, E>) -> Result<T, Scoped<E>> {
        // A statement that an earlier run prepared is not judged again, so each run prepares its own.
        conn.flush_prepared_statement_cache();
        authorizer::clear_last_refusal();
        let scope = self.clone();
        let _pushed = authorizer::push(Box::new(move |context| scope.judge(context, reach)));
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
        self.database.with_reader(move |conn| match scope.run(conn, Reach::Addressable, || work(conn)) {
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

    /// The clock of the database (`Options::clock`): the time of its writer and of its jobs.
    #[must_use]
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.database.clock()
    }

    /// `work` in the scope of the package, for the `also` step of a record write on the writer
    /// ([`Database::write_checked_also`]): its statements may name the package's own private tables only. A collection
    /// (its own, a peer's or the core's) is refused: a raw statement on it would skip the rules and the hooks of the
    /// record write. A refused statement gives `package_scope`, also when `work` ignored its error.
    pub fn scoped<T>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static {
        let scope = self.scope.clone();
        move |tx| scope.write_in_reach(tx, Reach::Private, work)
    }

    /// [`PackageDb::write`] for the call of a function (spec 8.9): it gives the sequence of the commit (`None` when the
    /// writer gave none), and no write commits after its call ended. The write takes `claim` when its work begins, and again
    /// at the last step of the work. A call that gave the claim up before (its limit ended it, or the connection went away)
    /// gets `server_error`, and the transaction rolls back.
    ///
    /// # Errors
    /// As [`PackageDb::write`], and `server_error` for a write whose call has ended.
    pub fn write_claimed<T: Send + 'static>(
        &self,
        claim: Arc<WriteClaim>,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(Option<u64>, T), WriteError> {
        let scope = self.scope.clone();
        let gone = || WriteError::ServerError("the call ended before its write".into());
        let (seq, value) = self.database.package_write(move |tx| {
            if !claim.begin() {
                return Err(gone());
            }
            let value = scope.write_in(tx, work)?;
            if !claim.commit() {
                return Err(gone());
            }
            Ok(value)
        })?;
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

    /// A write that `user` makes: the rules of `user` hold, and so do the guards and the `before` hooks of the server code
    /// `code`, as for a client write (`ferrobase-sync`, `write_batch`). `origin` names the request and `mark` is the
    /// impersonation mark of the session of `user`. No write commits after its call ended (`claim`, spec 8.9). It is the
    /// write of the caller of a function (`RustCall::db`). Blocking.
    ///
    /// # Errors
    /// `WriteError` of the write: `server_busy` when no write runtime is free, the refusal of a guard, and `server_error`
    /// for a write whose call has ended.
    pub fn write_for_user(
        &self,
        user: &User,
        (origin, mark): (Origin, Option<CommitMark>),
        ops: Vec<Op>,
        (code, claim): (&dyn ServerCode, Arc<WriteClaim>),
    ) -> Result<Written, WriteError> {
        // Each attempt takes the server code, the session and the guards again: after a `write_conflict` the guards run
        // on the new state (plan dav-4, Task 3d).
        crate::with_guard_retries(
            |error| matches!(error, WriteError::WriteConflict { .. }),
            |_| self.write_for_user_once(user, (origin.clone(), mark.clone()), ops.clone(), (code, claim.clone())),
        )
    }

    /// One attempt of [`PackageDb::write_for_user`].
    fn write_for_user_once(
        &self,
        user: &User,
        (origin, mark): (Origin, Option<CommitMark>),
        ops: Vec<Op>,
        (code, claim): (&dyn ServerCode, Arc<WriteClaim>),
    ) -> Result<Written, WriteError> {
        if claim.is_gone() {
            return Err(WriteError::ServerError("the call ended before its write ran".into()));
        }
        // The session and the guards are of one generation of the server code, which the writer checks (`pinned`).
        let pinned = code.pinned();
        let (code, generation): (&dyn ServerCode, Option<u64>) = match &pinned {
            Some((pinned, generation)) => (pinned.as_ref(), Some(*generation)),
            None => (code, None),
        };
        let mut decided = crate::Decided::generation(generation);
        let mut session = code.session(&ops).map_err(|_| WriteError::Busy)?;
        // The JS guards (with a session), then the guards of the Rust packages (plan dav-4, Task 3c).
        let guards = self.database.write_guards();
        if session.is_some() || guards.covers(&ops) {
            // A value above its `maxBytes` is refused here, before a guard gets a copy of it.
            self.database.check_max_bytes(&ops)?;
            // An insert has no `old` record; a row that the user cannot read is `None` too.
            let read = self.database.guard_read(user, &ops, session.as_deref()).map_err(|error| match error {
                QueryError::Stopped => WriteError::Busy,
                other => WriteError::Storage(other.to_string()),
            })?;
            if let Some(held) = session.as_mut() {
                code.guard(held.as_mut(), user, &origin, &ops, &read.olds)?;
            }
            read.check_guards(user, &origin, &ops)?;
            decided.read = read.read;
            self.database.guards_passed();
        }
        self.database.write_unless_gone_marked(&Authority::User(user.clone()), origin, ops, session, (claim, mark, decided))
    }

    /// The scope of the package: [`Database::seed_put`] takes it to push the layer around the work of a seed.
    #[must_use]
    pub fn scope(&self) -> PackageScope {
        (*self.scope).clone()
    }
}

/// A write of the package of `scope` with a step of core code first: `core` runs in the same transaction on the writer,
/// before the layer of the scope, and its value goes to `work`, which runs under the layer, as [`PackageDb::write`]. It
/// takes the `Database`, which no handle of a package gives, so package code cannot use it to run SQL outside its scope
/// (plan mail-1b, Task 3, review I1): it is for the handles that the core gives a package (the key check of the seal
/// handle reads and writes `_meta`). An error of `core` rolls the write back and `work` does not run.
///
/// # Errors
/// The error of `core`, and the errors of [`PackageDb::write`].
pub fn write_after_core<P, T: Send + 'static>(
    database: &Database,
    scope: &Arc<PackageScope>,
    core: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<P, WriteError> + Send + 'static,
    work: impl FnOnce(&rusqlite::Transaction<'_>, P) -> Result<T, WriteError> + Send + 'static,
) -> Result<T, WriteError> {
    let scope = scope.clone();
    let (_, value) = database.package_write(move |tx| {
        let first = core(tx)?;
        scope.write_in(tx, |tx| work(tx, first))
    })?;
    Ok(value)
}

impl PackageScope {
    /// Runs `work` in `tx` with the layer of this scope pushed (on the writer thread). A refusal of the layer gives
    /// `WriteError::PackageScope`, also when `work` ignored the error of the refused statement.
    pub(crate) fn write_in<T>(
        self: &Arc<Self>,
        tx: &rusqlite::Transaction<'_>,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError>,
    ) -> Result<T, WriteError> {
        self.write_in_reach(tx, Reach::Addressable, work)
    }

    /// [`PackageScope::write_in`] with the tables of `reach`.
    fn write_in_reach<T>(
        self: &Arc<Self>,
        tx: &rusqlite::Transaction<'_>,
        reach: Reach,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError>,
    ) -> Result<T, WriteError> {
        match self.run(tx, reach, || work(tx)) {
            Ok(value) => Ok(value),
            Err(Scoped::Refused(message)) if crate::audit::is_read_only_refusal(&message) => Err(WriteError::AuditReadOnly),
            Err(Scoped::Refused(message)) => Err(WriteError::PackageScope(refusal_text(message))),
            Err(Scoped::Failed(error)) => Err(error),
        }
    }

    /// Runs `work` on `conn` (the open transaction of the writer) with the layer of this scope pushed, with the tables
    /// that the package can address (the read of an offboard step, `crate::offboard::OffboardTx::read`). A refusal gives
    /// `WriteError::PackageScope`, also when `work` ignored the error of the refused statement.
    pub(crate) fn run_on<T>(
        self: &Arc<Self>,
        conn: &Connection,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, WriteError> {
        match self.run(conn, Reach::Addressable, || work(conn)) {
            Ok(value) => Ok(value),
            Err(Scoped::Refused(message)) => Err(WriteError::PackageScope(refusal_text(message))),
            Err(Scoped::Failed(error)) => Err(crate::database::write_storage(error)),
        }
    }

    /// True when the package of this scope may write `collection`: the reach rule of the layer, for one record write.
    pub(crate) fn can_write(&self, collection: &CollectionName) -> bool {
        self.access.can_address(&self.package, self.access.owner_of(&collection.table()))
    }
}
