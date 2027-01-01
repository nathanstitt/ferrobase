//! The offboard of a user delete (plan offboard, D2, D3 and rulings C2, C3, C5, C6): in the transaction of the delete,
//! the `before` step of each package runs, then core writes the new owner into each field that a schema declares with
//! `offboard: 'reassign'`, then the main step of each package runs. Each phase runs in package-name order. All of it runs
//! outside the auth scope, so the guard of the auth tables and of the `users` columns holds for it.
//! [`crate::Database::offboard_write`] runs the stage; the auth crate gives it the parties and the steps.
//!
//! A step that fails or refuses fails the delete: nothing of the transaction commits.
use std::{collections::BTreeMap, sync::Arc};

use rusqlite::Connection;

use crate::{
    authority::Authority,
    database::{Op, Place, WriteError, Writing, apply, call_hook, offboard_deadline, panic_message, transaction_gone, write_storage},
    names::{APP_PACKAGE, CollectionName, PackageName, RowId, UserId},
    package_scope::PackageScope,
    scalar::{Row, User, Value},
    schema::index_name,
    session::{Busy, HookAuthority, HookCall, HookInput, HookKind, HookReply, HookSession, Origin},
};

/// The counts that one offboard step gives back (ruling C2): at most [`MAX_COUNT_KEYS`] keys, each key
/// `^[a-z][a-zA-Z0-9_]{0,31}$`, each value at most [`MAX_COUNT`].
pub type OffboardCounts = BTreeMap<String, u64>;

/// The most keys of the counts of one step.
pub const MAX_COUNT_KEYS: usize = 32;

/// The largest count: 2^53 − 1, the largest integer that JSON readers keep exactly.
pub const MAX_COUNT: u64 = (1 << 53) - 1;

/// The longest key of the counts of one step, in bytes.
const MAX_COUNT_KEY_BYTES: usize = 32;

/// Where the offboard steps of a user delete come from: the Rust packages that run and the server code of the current
/// generation. The auth crate holds one for each instance.
pub trait OffboardSource: Send + Sync {
    /// The steps of one delete.
    ///
    /// # Errors
    ///
    /// [`Busy`] when no runtime is free in time for the JS offboard hooks.
    fn plan(&self) -> Result<OffboardPlan, Busy>;
}

/// The offboard steps of one delete: the session of the JS offboard hooks (`HookTable::offboard_before` and
/// `HookTable::offboard`), and the steps of the Rust packages.
#[derive(Default)]
pub struct OffboardPlan {
    /// The session of the JS offboard hooks; `None` when no JS package has one.
    pub session: Option<Box<dyn HookSession>>,
    /// The Rust steps, in any order: the writer runs each phase in package-name order.
    pub rust: Vec<RustStep>,
}

/// The phase of an offboard step (ruling C3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OffboardPhase {
    /// Before the core reassign: the step sees the rows as they were.
    Before,
    /// After the core reassign.
    Main,
}

/// The work of a Rust offboard step. It must use only the [`OffboardTx`] that it gets: each other database handle sends a
/// command to the writer, which runs this step, so the call waits for itself forever. It must cause no effect outside the
/// transaction: a dry run rolls the transaction back.
pub type StepWork = Box<dyn FnOnce(&mut OffboardTx<'_>, &OffboardInput) -> Result<OffboardCounts, OffboardError> + Send>;

/// One offboard step of one Rust package.
pub struct RustStep {
    /// The package.
    pub package: PackageName,
    /// The phase.
    pub phase: OffboardPhase,
    /// What the SQL of the package can reach: the reads of the step run under its layer, and each write of the step
    /// names a collection that the package can address.
    pub scope: Arc<PackageScope>,
    /// The work.
    pub run: StepWork,
}

/// The leaver as the users row was before the delete.
#[derive(Debug, Clone, PartialEq)]
pub struct OffboardUser {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The email address, when the user has one.
    pub email: Option<String>,
    /// The user name, when the user has one.
    pub username: Option<String>,
    /// The role.
    pub role: String,
}

/// The new owner of the leaver's rows.
#[derive(Debug, Clone, PartialEq)]
pub struct OffboardTarget {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The role.
    pub role: String,
}

/// What the check of the delete (`first` of [`crate::Database::offboard_write`]) gives, in the auth scope: the leaver,
/// the new owner and the actor that it found, and the options and the marks of the request.
#[derive(Debug, Clone, PartialEq)]
pub struct OffboardParties {
    /// The leaver.
    pub leaver: OffboardUser,
    /// The new owner; `None` when the delete keeps the rows (always for a self-delete).
    pub to: Option<OffboardTarget>,
    /// The user who deletes; `None` for the CLI and the system.
    pub actor: Option<User>,
    /// The options of the request, which core does not read (ruling C1); empty when the request has none.
    pub options: serde_json::Map<String, serde_json::Value>,
    /// True for a dry run (ruling C5): the writer runs all of the write and then rolls it back.
    pub dry_run: bool,
    /// True when the leaver deletes their own account (ruling C6).
    pub self_delete: bool,
}

/// What each offboard step gets.
#[derive(Debug, Clone, PartialEq)]
pub struct OffboardInput {
    /// The leaver.
    pub user: OffboardUser,
    /// The new owner; `None` when the delete keeps the rows.
    pub to: Option<OffboardTarget>,
    /// The user who deletes; `None` for the CLI and the system.
    pub actor: Option<User>,
    /// The options of the request; empty when the request has none.
    pub options: serde_json::Map<String, serde_json::Value>,
    /// True for a dry run.
    pub dry_run: bool,
    /// True for a self-delete (`ctx.self` in JS).
    pub self_delete: bool,
}

/// Why a Rust offboard step stopped the delete.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum OffboardError {
    /// The package refuses the delete: the caller gets `offboard_refused` with the code and the message.
    #[error("{code}: {message}")]
    Refused {
        /// The package's code, in `snake_case`.
        code: String,
        /// The package's message.
        message: String,
    },
    /// The step failed. The text goes to the log only. The delete fails with `offboard_failed`, but a step whose write went
    /// over `writes.maxChangeBytes` fails it with that [`WriteError::TooLarge`] (`write_too_large`; ruling 26, G226).
    #[error("the offboard step failed: {0}")]
    Failed(String),
}

impl From<WriteError> for OffboardError {
    fn from(error: WriteError) -> OffboardError {
        OffboardError::Failed(format!("{}: {error}", error.code()))
    }
}

/// What the offboard stage did: the count of the rewritten rows of each declared field, keyed `<collection>.<field>`, and
/// the counts of each package. A field with no rewritten row and a package with no counts have no key.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OffboardReport {
    /// The counts of the core reassign.
    pub reassigned: BTreeMap<String, u64>,
    /// The counts of each package: the counts of its two phases, summed by key.
    pub packages: BTreeMap<PackageName, OffboardCounts>,
}

/// The record writes of a step on the open transaction (the `Writing` of the writer). A trait object, so that
/// [`OffboardTx`] has one lifetime.
pub(crate) trait StepWrites {
    /// The connection of the open transaction.
    fn conn(&self) -> &Connection;

    /// The ops with full authority and no session, in a savepoint: a refused op leaves nothing of the ops.
    fn apply_ops(&mut self, origin: &Origin, ops: Vec<Op>) -> Result<Vec<Row>, WriteError>;
}

impl StepWrites for Writing<'_, '_> {
    fn conn(&self) -> &Connection {
        self.conn
    }

    fn apply_ops(&mut self, origin: &Origin, ops: Vec<Op>) -> Result<Vec<Row>, WriteError> {
        let start = self.feed.capture.recorded();
        let (jobs_before, kv_before) = (self.batch.jobs_added, self.batch.kv_written);
        self.conn.execute_batch("SAVEPOINT offboard_step").map_err(write_storage)?;
        let place = Place { origin, outer: None, chain: &[], guards_in_tx: false, records: true };
        let mut records = Vec::new();
        let mut failure = None;
        for op in ops {
            match apply(self, None, &Authority::Full, &place, op, None) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => {}
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        // A fatal error of an op, or a transaction that SQLite ended: no savepoint statement runs after it.
        if let Some(fatal) = self.batch.fatal.clone().or_else(|| transaction_gone(self.conn)) {
            return Err(fatal);
        }
        let Some(error) = failure else {
            self.conn.execute_batch("RELEASE offboard_step").map_err(write_storage)?;
            return Ok(records);
        };
        self.conn.execute_batch("ROLLBACK TO offboard_step; RELEASE offboard_step").map_err(write_storage)?;
        // The capture forgets the changes that the savepoint undid, so that the commit does not send them.
        self.feed.capture.truncate(start);
        self.batch.jobs_added = jobs_before;
        self.batch.kv_written = kv_before;
        self.batch.deleted.read = self.batch.deleted.read.min(start);
        Err(error)
    }
}

/// The transaction of the delete, as a Rust offboard step sees it: reads under the layer of its package, and record
/// writes (full authority, no rules, no hooks) of the collections that the package can address. Outside the auth scope.
pub struct OffboardTx<'t> {
    writes: &'t mut dyn StepWrites,
    scope: &'t Arc<PackageScope>,
    origin: &'t Origin,
    /// The first refusal of the layer or failure of the transaction: the step then fails, also when it ignored the
    /// error.
    spoiled: Option<WriteError>,
}

impl OffboardTx<'_> {
    /// The package of the step.
    #[must_use]
    pub fn package(&self) -> &PackageName {
        &self.scope.package
    }

    /// Runs `work` on the transaction with the layer of the package: it reaches the package's private tables and the
    /// collections that the package can address. Use bound parameters for each value.
    ///
    /// The layer does not stop a raw `INSERT`, `UPDATE` or `DELETE` on an addressable collection here, but such a write
    /// skips the checks of the data layer (types, required fields, relations, versions). Use `read` to read, and write
    /// collection rows with [`OffboardTx::write`] only; a raw write here is for the package's own private tables.
    ///
    /// # Errors
    ///
    /// `package_scope` for a refused statement (also a refusal of the auth guard), and `storage` for a failure of SQLite.
    pub fn read<T>(&mut self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, WriteError> {
        let result = self.scope.run_on(self.writes.conn(), work);
        self.note(result)
    }

    /// Applies `ops` in order, all or none, with full authority: no rule and no hook run; the type, required, unique and
    /// relation checks and the change capture do. Each op must name a collection that the package can address.
    ///
    /// # Errors
    ///
    /// `package_scope` for a collection that the package cannot address (no op runs), and the error of the first op that
    /// fails (no op of the call stays).
    pub fn write(&mut self, ops: Vec<Op>) -> Result<Vec<Row>, WriteError> {
        let out_of_reach = ops.iter().map(op_collection).find(|collection| !self.scope.can_write(collection));
        if let Some(collection) = out_of_reach {
            let refused = WriteError::PackageScope(format!(
                "package_scope: the package {} cannot write the collection {collection}",
                self.scope.package
            ));
            return self.note(Err(refused));
        }
        let result = self.writes.apply_ops(self.origin, ops);
        self.note(result)
    }

    /// Runs `sql` with `params` on the transaction through the statement cache, with no layer: a test shows with it that
    /// a statement prepared on one side of the auth scope is not used again on the other side.
    ///
    /// # Errors
    ///
    /// `storage` with the text of the refusal (`crate::explain_denied`) or of the failure.
    #[cfg(any(test, feature = "test-support"))]
    pub fn execute_cached_for_tests(&mut self, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Result<usize, WriteError> {
        let result = self
            .writes
            .conn()
            .prepare_cached(sql)
            .and_then(|mut statement| statement.execute(params))
            .map_err(|error| write_storage(crate::guard::explain(error)));
        self.note(result)
    }

    /// Keeps the first refusal of the layer and the first error that a retry would not fix.
    fn note<T>(&mut self, result: Result<T, WriteError>) -> Result<T, WriteError> {
        if let Err(error) = &result
            && self.spoiled.is_none()
            && (matches!(error, WriteError::PackageScope(_)) || !error.is_decided())
        {
            self.spoiled = Some(error.clone());
        }
        result
    }
}

fn op_collection(op: &Op) -> &CollectionName {
    match op {
        Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection,
    }
}

/// The failure of the step of `package`: the cause goes to the log; the error names the package only. A write that
/// [`kept`] keeps has its own error.
fn failed(package: &PackageName, cause: &str) -> WriteError {
    tracing::error!(event = "offboard_failed", package = %package, cause = %cause, "an offboard step failed; the user delete rolls back");
    WriteError::Offboard { package: package.clone(), refusal: None }
}

/// The error of the delete when the write `error` of the step of `package` failed it. A write over
/// `writes.maxChangeBytes` stays `write_too_large`, as a too-large delete itself (ruling 26, G226): the caller sees the
/// same code and the package goes to the log. Each other error is [`failed`].
fn kept(package: &PackageName, error: WriteError) -> WriteError {
    let cause = format!("{}: {error}", error.code());
    let failure = failed(package, &cause);
    if matches!(error, WriteError::TooLarge { .. }) { error } else { failure }
}

/// Why `counts` is not a valid record of counts (ruling C2), or `None` when it is.
fn counts_problem(counts: &OffboardCounts) -> Option<String> {
    if counts.len() > MAX_COUNT_KEYS {
        return Some(format!("the counts have {} keys; the most is {MAX_COUNT_KEYS}", counts.len()));
    }
    let good_key = |key: &str| {
        let mut chars = key.chars();
        key.len() <= MAX_COUNT_KEY_BYTES
            && chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    if let Some(key) = counts.keys().find(|key| !good_key(key)) {
        return Some(format!("the count key {key:?} does not match ^[a-z][a-zA-Z0-9_]{{0,31}}$"));
    }
    counts.iter().find(|(_, count)| **count > MAX_COUNT).map(|(key, _)| format!("the count {key:?} is above {MAX_COUNT}"))
}

/// Adds the counts of one step of `package` to `report`: a key that both phases give is summed.
fn add_counts(report: &mut OffboardReport, package: &PackageName, counts: OffboardCounts) -> Result<(), WriteError> {
    if let Some(problem) = counts_problem(&counts) {
        return Err(failed(package, &problem));
    }
    if counts.is_empty() {
        return Ok(());
    }
    let merged = report.packages.entry(package.clone()).or_default();
    for (key, count) in counts {
        let total = merged.entry(key).or_default();
        *total = total.checked_add(count).filter(|sum| *sum <= MAX_COUNT).ok_or_else(|| failed(package, "a summed count is too large"))?;
    }
    Ok(())
}

/// One step of a phase.
enum Step {
    Rust(RustStep),
    Js(usize),
}

/// The offboard stage of a delete, outside the auth scope (the writer left it): the `before` steps, the core reassign
/// when the delete has a new owner, then the main steps. In each phase the steps run in package-name order (for one
/// package, its Rust step first).
pub(crate) fn run_stage(
    w: &mut Writing<'_, '_>,
    origin: &Origin,
    parties: OffboardParties,
    plan: OffboardPlan,
) -> Result<OffboardReport, WriteError> {
    let OffboardParties { leaver, to, actor, options, dry_run, self_delete } = parties;
    let input = OffboardInput { user: leaver, to, actor, options, dry_run, self_delete };
    let OffboardPlan { mut session, rust } = plan;
    let (before, main): (Vec<RustStep>, Vec<RustStep>) = rust.into_iter().partition(|step| step.phase == OffboardPhase::Before);
    let mut report = OffboardReport::default();
    run_phase(w, origin, &input, (OffboardPhase::Before, before), session.as_deref_mut(), &mut report)?;
    if let Some(to) = &input.to {
        report.reassigned = reassign(w, origin, &input.user.id, &to.id)?;
    }
    run_phase(w, origin, &input, (OffboardPhase::Main, main), session.as_deref_mut(), &mut report)?;
    Ok(report)
}

/// Runs the steps of one phase in package-name order and adds their counts to `report`.
fn run_phase(
    w: &mut Writing<'_, '_>,
    origin: &Origin,
    input: &OffboardInput,
    (phase, rust): (OffboardPhase, Vec<RustStep>),
    mut session: Option<&mut (dyn HookSession + 'static)>,
    report: &mut OffboardReport,
) -> Result<(), WriteError> {
    let mut steps: Vec<(PackageName, Step)> = rust.into_iter().map(|step| (step.package.clone(), Step::Rust(step))).collect();
    if let Some(session) = session.as_deref() {
        let table = session.table();
        let hooks = match phase {
            OffboardPhase::Before => &table.offboard_before,
            OffboardPhase::Main => &table.offboard,
        };
        steps.extend(hooks.iter().map(|(package, index)| (package.clone(), Step::Js(*index))));
    }
    // A stable sort: the Rust step of a package stays before its JS step.
    steps.sort_by(|(a, _), (b, _)| a.cmp(b));
    for (package, step) in steps {
        let counts = match step {
            Step::Rust(step) => run_rust(w, origin, input, step)?,
            Step::Js(index) => {
                let Some(session) = session.as_deref_mut() else {
                    return Err(failed(&package, "a JS offboard hook has no session"));
                };
                run_js(w, origin, (input, phase), &package, index, session)?
            }
        };
        if let Some(gone) = transaction_gone(w.conn) {
            return Err(gone);
        }
        add_counts(report, &package, counts)?;
    }
    Ok(())
}

/// Writes `to` into each declared reassign field of each row that points at `leaver`: one validated update for each
/// row, with full authority and no session, in package, table, field order. The first refused update fails the delete;
/// a unique clash gives [`WriteError::ReassignConflict`]. There is no cap of rows: the writer holds the transaction while
/// it runs. Returns the count of each field that has rewritten rows.
fn reassign(w: &mut Writing<'_, '_>, origin: &Origin, leaver: &UserId, to: &UserId) -> Result<BTreeMap<String, u64>, WriteError> {
    let fields: Vec<(CollectionName, String)> =
        w.schema.offboard_fields().map(|(collection, field)| (collection.clone(), field.to_string())).collect();
    let place = Place { origin, outer: None, chain: &[], guards_in_tx: false, records: false };
    let mut reassigned = BTreeMap::new();
    for (collection, field) in fields {
        let ids = ids_pointing_at(w.conn, &collection, &field, leaver)?;
        let count = u64::try_from(ids.len()).unwrap_or(u64::MAX);
        for id in ids {
            let set = Row::from([(field.clone(), Value::Text(to.as_str().to_string()))]);
            let op = Op::Update { collection: collection.clone(), id, set };
            apply(w, None, &Authority::Full, &place, op, None).map_err(|error| reassign_error(w, &collection, &field, error))?;
        }
        if count > 0 {
            reassigned.insert(format!("{collection}.{field}"), count);
        }
    }
    Ok(reassigned)
}

/// The error of an update of the reassign of `collection`.`field`: a unique clash names the field, the index and the
/// package that owns the field (ruling C3).
fn reassign_error(w: &Writing<'_, '_>, collection: &CollectionName, field: &str, error: WriteError) -> WriteError {
    let WriteError::Taken { fields, .. } = &error else { return error };
    let package = if collection.package().is_none() && w.schema.app_user_fields().contains(field) {
        APP_PACKAGE.to_string()
    } else {
        collection.package().map_or_else(|| PackageName::builtin().to_string(), ToString::to_string)
    };
    WriteError::ReassignConflict { field: format!("{collection}.{field}"), index: index_name(&collection.table(), fields), package }
}

/// The ids of the rows of `collection` whose `field` is `user`, in id order.
fn ids_pointing_at(conn: &Connection, collection: &CollectionName, field: &str, user: &UserId) -> Result<Vec<RowId>, WriteError> {
    // The table and the field come from the compiled schema, whose names are checked, so they are safe as quoted
    // identifiers; the user id is bound.
    let sql = format!("SELECT \"id\" FROM \"{}\" WHERE \"{field}\" = ?1 ORDER BY \"id\"", collection.table());
    let mut statement = conn.prepare(&sql).map_err(write_storage)?;
    let ids = statement.query_map([user.as_str()], |row| row.get::<_, String>(0)).map_err(write_storage)?;
    ids.map(|id| id.map(RowId::from).map_err(write_storage)).collect()
}

/// Runs one Rust step and gives its counts. A panic of the step fails the delete.
fn run_rust(w: &mut Writing<'_, '_>, origin: &Origin, input: &OffboardInput, step: RustStep) -> Result<OffboardCounts, WriteError> {
    let RustStep { package, scope, run, .. } = step;
    let (result, spoiled) = {
        let mut tx = OffboardTx { writes: &mut *w, scope: &scope, origin, spoiled: None };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut tx, input)));
        (result, tx.spoiled)
    };
    if let Some(fatal) = w.batch.fatal.clone() {
        return Err(kept(&package, fatal));
    }
    match (result, spoiled) {
        (Err(payload), _) => Err(failed(&package, &format!("the step panicked: {}", panic_message(payload)))),
        (Ok(Err(OffboardError::Refused { code, message })), None) => Err(WriteError::Offboard { package, refusal: Some((code, message)) }),
        (Ok(Err(OffboardError::Failed(cause))), None) => Err(failed(&package, &cause)),
        (Ok(_), Some(spoiled)) => Err(kept(&package, spoiled)),
        (Ok(Ok(counts)), None) => Ok(counts),
    }
}

/// Runs the JS offboard hook `index` of `package` in `phase`, under the transaction limit for hooks (CPU) and the wall
/// limit for hooks, and gives its counts. Its writes run their guards and `before` hooks. The delete runs no
/// `beforeCommit` hook. Its `after` hooks run after the commit, with `user` = the signed-in caller of R44, and null for
/// the CLI, a seed, `auth.admin.remove` and a self-delete.
fn run_js(
    w: &mut Writing<'_, '_>,
    origin: &Origin,
    (input, phase): (&OffboardInput, OffboardPhase),
    package: &PackageName,
    index: usize,
    session: &mut dyn HookSession,
) -> Result<OffboardCounts, WriteError> {
    let users = CollectionName::new(&PackageName::builtin(), crate::guard::USERS_TABLE)
        .map_err(|error| failed(package, &format!("the name of users: {error}")))?;
    let call = HookCall {
        kind: HookKind::Offboard,
        index,
        collection: users,
        operation: None,
        input: HookInput::Offboard { phase, input: Box::new(input.clone()) },
        origin: origin.clone(),
        // The hook writes through `ctx.db`, with full authority.
        authority: HookAuthority::Full,
    };
    let deadline = offboard_deadline(w);
    let place = Place { origin, outer: None, chain: &[], guards_in_tx: false, records: false };
    match call_hook(w, session, call, deadline, &place) {
        Ok((HookReply::Done, _)) => Ok(OffboardCounts::new()),
        Ok((HookReply::Counts(counts), _)) => Ok(counts),
        Ok((HookReply::Record(_), _)) => Err(failed(package, "an offboard hook returned a record; it returns counts or nothing")),
        Err(WriteError::Rejected { reason, message, .. }) => {
            Err(WriteError::Offboard { package: package.clone(), refusal: Some((reason, message)) })
        }
        Err(WriteError::ServerError(detail)) => Err(failed(package, &detail)),
        Err(error) => Err(kept(package, error)),
    }
}
