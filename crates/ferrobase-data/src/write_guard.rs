//! The write guards of Rust packages (plan dav-4, Task 3c): the seam that lets a Rust package refuse a user's write to a
//! collection, as a JS guard (`hooks.guard`, spec 9.1) does.
//!
//! A guard runs where the JS guards run and after them: before the transaction for a batch of a user (a client batch, a
//! write of a Rust package's user handle, a `db.as(user)` write of a call, the write of a function's caller), and inside
//! the transaction for a write of `tx.as(user)` or of a hook's `db.as(user)`. It runs only for a user's op: a system
//! write (a seed, a migration, a job with full authority, the demo reset) runs no guard, as no JS guard runs for it. It
//! gets the input of a JS guard: the user, the origin, the collection, the operation, the new values and `old`, the row
//! after the earlier ops of the batch on the same id ([`Database::guard_read`]). Its refusal is the refusal of the write,
//! in the shape of a JS guard's refusal ([`WriteError::Rejected`]).
//!
//! The guards before the transaction read the last commit, not the state in the writer. So the writer checks each row
//! that a guard covers: when its `_version` is not the one that the guards read, the write is refused with
//! [`WriteError::WriteConflict`] before its first op, and the caller runs the guards again on the new state
//! ([`with_guard_retries`], at most [`GUARD_ATTEMPTS`] attempts).
//!
//! The table belongs to one database ([`Database::write_guards`]), so two databases of one process never share it. A
//! guard is called with no lock of the table held. A guard that panics fails the write closed with `server_error`.
use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, PoisonError, RwLock};

use crate::{CollectionName, Database, HookSession, Op, Operation, Origin, PackageName, QueryError, Row, RowId, User, Value, WriteError};

/// The most attempts of a user's write whose guarded rows changed before the writer reached it: the first one and two
/// retries. After the last one the caller gets `write_conflict`.
pub const GUARD_ATTEMPTS: usize = 3;

/// The `_version` of one row that a guard of a write read, at the read of the guards (`None`: no row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardedVersion {
    /// The collection of the row.
    pub collection: CollectionName,
    /// The id of the row.
    pub id: RowId,
    /// The `_version` of the row in the snapshot of the guards; `None` when the row did not exist or the user could not
    /// read it.
    pub version: Option<i64>,
}

/// What the guards of a user's batch read before the transaction ([`Database::guard_read`]), and the Rust guards that
/// cover each op. Coverage is decided one time, there: [`GuardRead::check_guards`] runs exactly the guards whose rows
/// `read` holds, so a guard cannot run on an op whose row the writer does not check.
#[derive(Clone)]
pub struct GuardRead {
    /// The `old` record of each op, in op order.
    pub olds: Vec<Option<Row>>,
    /// The `_version` of each distinct row on which an op that a guard covers acts, from the same snapshot as `olds`.
    pub read: Vec<GuardedVersion>,
    /// The Rust guards that cover each op, in op order and in package-name order for one op. A guard whose `covers`
    /// panicked is there as `Err`: the check fails the write closed at that place.
    rust: Vec<Vec<Cover>>,
}

/// A guard that covers an op, or the panic of its `covers`.
type Cover = Result<Arc<dyn WriteGuard>, Panicked>;

impl std::fmt::Debug for GuardRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rust: Vec<usize> = self.rust.iter().map(Vec::len).collect();
        f.debug_struct("GuardRead").field("olds", &self.olds).field("read", &self.read).field("rust_guards_by_op", &rust).finish()
    }
}

impl GuardRead {
    /// Runs the Rust guards of each op of `ops`, in op order: the guards that [`Database::guard_read`] found for the same
    /// `ops`, with `old` from [`GuardRead::olds`]. It does not ask a guard's `covers` again.
    ///
    /// # Errors
    ///
    /// The first refusal, or `server_error` for a guard that panicked (in `covers` or in `check`) and for `ops` whose
    /// count is not that of the read.
    pub fn check_guards(&self, user: &User, origin: &Origin, ops: &[Op]) -> Result<(), WriteError> {
        // Other ops than those of the read would run an op with no guard: fail closed.
        if ops.len() != self.rust.len() || ops.len() != self.olds.len() {
            tracing::error!(ops = ops.len(), read = self.rust.len(), "the guards got other ops than their read; the write fails");
            return Err(WriteError::ServerError("the guards of a write got other ops than their read".into()));
        }
        for (place, op) in ops.iter().enumerate() {
            let Some(covering) = self.rust.get(place).filter(|covering| !covering.is_empty()) else { continue };
            let values = match op {
                Op::Insert { row, .. } => Some(row),
                Op::Update { set, .. } => Some(set),
                Op::Delete { .. } => None,
            };
            let old = self.olds.get(place).and_then(Option::as_ref);
            let guarded = GuardedOp { user, origin, collection: collection_of(op), operation: Operation::of(op), values, old };
            run_covering(covering, &guarded)?;
        }
        Ok(())
    }
}

/// The decision before the writer of a user's write: the generation of the server code whose guards ran
/// ([`crate::ServerCode::pinned`]; `None`: no check) and the rows that the guards read (empty: no check). The writer
/// refuses the write with `server_busy` for another generation and with `write_conflict` for a changed row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decided {
    /// The generation of the server code of the guards.
    pub generation: Option<u64>,
    /// The rows that the guards read, with their versions.
    pub read: Vec<GuardedVersion>,
}

impl Decided {
    /// A decision with the generation `generation` and no guarded row.
    #[must_use]
    pub fn generation(generation: Option<u64>) -> Decided {
        Decided { generation, read: Vec::new() }
    }
}

/// Runs `attempt` (with the number of the attempt, from 1) again while its error is a conflict (`conflict`) and fewer
/// than [`GUARD_ATTEMPTS`] attempts ran. Each attempt must run the guards again on the new state, and must take the
/// server code and the session again.
///
/// # Errors
///
/// The error of the last attempt: a conflict after the last attempt, or any other error at once.
pub fn with_guard_retries<T, E>(conflict: impl Fn(&E) -> bool, mut attempt: impl FnMut(usize) -> Result<T, E>) -> Result<T, E> {
    let mut number = 1;
    loop {
        match attempt(number) {
            Err(error) if number < GUARD_ATTEMPTS && conflict(&error) => {
                tracing::debug!(event = "write_conflict", attempt = number, "a row that a guard read changed; the guards run again");
                number += 1;
            }
            other => return other,
        }
    }
}

/// One op as a write guard gets it: the input of a JS guard (spec 9.1).
#[derive(Debug, Clone, Copy)]
pub struct GuardedOp<'a> {
    /// The user of the write.
    pub user: &'a User,
    /// The origin of the write.
    pub origin: &'a Origin,
    /// The collection of the op.
    pub collection: &'a CollectionName,
    /// The operation of the op.
    pub operation: Operation,
    /// The row of an insert, or the fields of an update; `None` for a delete.
    pub values: Option<&'a Row>,
    /// `None` for an insert. For an update and a delete, the row after the earlier ops of the batch on the same id (their
    /// sent values); for the first op on an id, the stored row as the user reads it (`None` for no row and for a row
    /// that the user cannot read). See [`Database::guard_read`].
    pub old: Option<&'a Row>,
}

/// The guard of a Rust package on the writes of some collections.
pub trait WriteGuard: Send + Sync {
    /// True when the guard checks the writes of `operation` on `collection`. It is called for each op of each user's
    /// write, so it must be cheap and must not read the database.
    fn covers(&self, collection: &CollectionName, operation: Operation) -> bool;

    /// Checks one op that [`WriteGuard::covers`] names. It may read the database only on a reader (a write of it would
    /// wait for the writer, which can be the thread that calls it).
    ///
    /// # Errors
    ///
    /// The refusal of the write: [`WriteError::Rejected`] for a refusal of the app's rule, any other error to fail the
    /// write (fail closed).
    fn check(&self, op: &GuardedOp<'_>) -> Result<(), WriteError>;
}

/// The write guards of the started Rust packages of one database, by package name. A clone shares the table.
#[derive(Clone, Default)]
pub struct WriteGuards {
    table: Arc<RwLock<BTreeMap<PackageName, Arc<dyn WriteGuard>>>>,
}

impl WriteGuards {
    /// Adds the guard of `package` (it replaces the one before), at the start of the package.
    pub fn add(&self, package: &PackageName, guard: Arc<dyn WriteGuard>) {
        self.table.write().unwrap_or_else(PoisonError::into_inner).insert(package.clone(), guard);
    }

    /// Takes away the guard of `package`, at the stop of the package.
    pub fn remove(&self, package: &PackageName) {
        self.table.write().unwrap_or_else(PoisonError::into_inner).remove(package);
    }

    /// The guards now, in package-name order. The lock is not held after the copy.
    fn snapshot(&self) -> Vec<Arc<dyn WriteGuard>> {
        self.table.read().unwrap_or_else(PoisonError::into_inner).values().cloned().collect()
    }

    /// True when a guard covers an op of `ops`: the caller then reads the stored rows for the guards
    /// ([`Database::guard_read`], which decides the coverage of each op). A guard whose `covers` panics covers the op,
    /// and [`GuardRead::check_guards`] then fails the write. This answer only decides whether to read: a guard that it
    /// misses runs nowhere, and its op has no check to miss.
    #[must_use]
    pub fn covers(&self, ops: &[Op]) -> bool {
        let guards = self.snapshot();
        !guards.is_empty()
            && ops.iter().any(|op| {
                let (collection, operation) = (collection_of(op), Operation::of(op));
                guards.iter().any(|guard| covers_or_panics(guard.as_ref(), collection, operation) != Ok(false))
            })
    }

    /// The guards that cover `operation` on `collection`, in package-name order (a guard whose `covers` panics is there
    /// as `Err`).
    fn covering(&self, collection: &CollectionName, operation: Operation) -> Vec<Cover> {
        covering(&self.snapshot(), collection, operation)
    }

    /// Runs the guards of one op of a user inside the transaction (`tx.as(user)`, a hook's `db.as(user)`), after its JS
    /// guards.
    pub(crate) fn check_op(&self, op: &GuardedOp<'_>) -> Result<(), WriteError> {
        let guards = self.snapshot();
        if guards.is_empty() {
            return Ok(());
        }
        check_with(&guards, op)
    }
}

/// Runs each guard of `guards` that covers `guarded`. A panic of a guard, in `covers` or in `check`, fails the write
/// (fail closed). The panic is caught here, so it never reaches the writer thread, which takes the next write.
fn check_with(guards: &[Arc<dyn WriteGuard>], guarded: &GuardedOp<'_>) -> Result<(), WriteError> {
    run_covering(&covering(guards, guarded.collection, guarded.operation), guarded)
}

/// The guards of `guards` that cover `operation` on `collection`, in their order; a guard whose `covers` panics is
/// there as `Err`.
fn covering(guards: &[Arc<dyn WriteGuard>], collection: &CollectionName, operation: Operation) -> Vec<Cover> {
    guards
        .iter()
        .filter_map(|guard| match covers_or_panics(guard.as_ref(), collection, operation) {
            Ok(false) => None,
            Ok(true) => Some(Ok(guard.clone())),
            Err(Panicked) => Some(Err(Panicked)),
        })
        .collect()
}

/// Runs the guards `covering` on `guarded`, in order. A guard whose `covers` panicked, and a panic of a `check`, fail
/// the write at that place (fail closed); the panic is caught here, so it never reaches the writer thread.
fn run_covering(covering: &[Cover], guarded: &GuardedOp<'_>) -> Result<(), WriteError> {
    let (collection, operation) = (guarded.collection, guarded.operation);
    for cover in covering {
        let Ok(guard) = cover else { return Err(panicked(collection, operation)) };
        match std::panic::catch_unwind(AssertUnwindSafe(|| guard.check(guarded))) {
            Ok(result) => result?,
            Err(_) => return Err(panicked(collection, operation)),
        }
    }
    Ok(())
}

/// A guard that panicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Panicked;

/// The answer of `guard.covers`, with its panic caught.
fn covers_or_panics(guard: &dyn WriteGuard, collection: &CollectionName, operation: Operation) -> Result<bool, Panicked> {
    std::panic::catch_unwind(AssertUnwindSafe(|| guard.covers(collection, operation))).map_err(|_| Panicked)
}

/// The failure of a write whose guard panicked, with its log line (no row value).
fn panicked(collection: &CollectionName, operation: Operation) -> WriteError {
    tracing::error!(event = "rust_guard_failed", collection = %collection, operation = operation.as_str(), "a guard of a Rust package panicked; the write fails");
    WriteError::ServerError(format!("collection \"{collection}\", {}: a guard of a Rust package failed", operation.as_str()))
}

/// The id of the row of an insert (empty when the row has no text id: the write refuses it later).
fn inserted_id(row: &Row) -> RowId {
    match row.get("id") {
        Some(Value::Text(id)) => RowId::from(id.clone()),
        _ => RowId::from(String::new()),
    }
}

fn collection_of(op: &Op) -> &CollectionName {
    match op {
        Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection,
    }
}

impl Database {
    /// The write guards of the Rust packages of this database: the start of a package adds its guard, its stop takes
    /// it away.
    #[must_use]
    pub fn write_guards(&self) -> &WriteGuards {
        &self.write_guards
    }

    /// What the guards of a user's batch read before the transaction (spec 9.1), from one read transaction.
    ///
    /// `olds` holds the `old` record of each op for the JS guards and the write guards: `None` for an insert. For an
    /// update and a delete, the row as the earlier ops of the batch on the same id left it: an earlier insert gives the
    /// values that it sent, an earlier update merges the fields that it sent, an earlier delete gives `None`. These are
    /// the sent values, before defaults, normalization, the `before` hooks and the read rule. The first op on an id gets
    /// the stored row as `user` reads it (`None` for no row and for a row that `user` cannot read; the row has each field,
    /// also one that a field read rule hides). So two ops of one batch cannot each pass with half of a refused state that
    /// their sent values make; a state that a default or a hook makes is not seen.
    ///
    /// `read` holds the `_version` of each distinct row on which an op acts that a guard covers: a JS guard of `session`
    /// (the table of the pinned session, which the guards of the same session run by) or a write guard. The write guards
    /// of each op are decided here one time and kept in the answer, and [`GuardRead::check_guards`] runs exactly those,
    /// so a guard never runs on an op whose row is not in `read`. Each version is from the same snapshot as `olds`
    /// (`None`: no row, or a row that `user` cannot read). The writer refuses the write with `write_conflict` when a row
    /// of it, as `user` reads it, changed before the writer reached the write, so a guard never passes on a row that
    /// another write changed after the read.
    ///
    /// # Errors
    ///
    /// The error of the read.
    pub fn guard_read(&self, user: &User, ops: &[Op], session: Option<&dyn HookSession>) -> Result<GuardRead, QueryError> {
        let ids: Vec<(CollectionName, RowId)> = ops
            .iter()
            .map(|op| match op {
                Op::Insert { collection, row } => (collection.clone(), inserted_id(row)),
                Op::Update { collection, id, .. } | Op::Delete { collection, id } => (collection.clone(), id.clone()),
            })
            .collect();
        let stored = self.stored_rows_versioned(user, &ids)?;
        let mut read: Vec<GuardedVersion> = Vec::new();
        let mut rust = Vec::with_capacity(ops.len());
        for (op, ((collection, id), (_, version))) in ops.iter().zip(ids.iter().zip(&stored)) {
            let operation = Operation::of(op);
            let by_js = session.is_some_and(|session| session.table().guard.contains_key(&(collection.clone(), operation)));
            let covering = self.write_guards.covering(collection, operation);
            if (by_js || !covering.is_empty()) && !read.iter().any(|entry| entry.collection == *collection && entry.id == *id) {
                read.push(GuardedVersion { collection: collection.clone(), id: id.clone(), version: *version });
            }
            rust.push(covering);
        }
        let stored = ops.iter().zip(stored).map(|(op, (row, _))| if matches!(op, Op::Insert { .. }) { None } else { row });
        Ok(GuardRead { olds: batch_olds(ops, stored), read, rust })
    }

    /// Marks the end of the guards of a user's write on a top-level path, before its send to the writer. A build with the
    /// feature `test-support` holds the write here when a test armed the hold (`Database::hold_after_guards_for_tests`);
    /// any other build does nothing.
    #[cfg(not(any(test, feature = "test-support")))]
    #[inline]
    pub fn guards_passed(&self) {}

    /// Marks the end of the guards of a user's write on a top-level path, before its send to the writer: when a test
    /// armed the hold ([`Database::hold_after_guards_for_tests`]), the write sends on `reached` and waits for `release`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn guards_passed(&self) {
        let armed = {
            let mut held = self.guard_hold.0.lock().unwrap_or_else(PoisonError::into_inner);
            match held.as_mut() {
                Some(armed) if armed.count > 0 => {
                    armed.count -= 1;
                    Some((armed.reached.clone(), armed.release.clone()))
                }
                _ => None,
            }
        };
        if let Some((reached, release)) = armed {
            let _ = reached.send(());
            // A dropped `release` lets the write go on, as a release does.
            let _ = release.lock().unwrap_or_else(PoisonError::into_inner).recv();
        }
    }

    /// Holds the next `count` user's writes of the top-level paths after their guards and before the writer
    /// ([`Database::guards_passed`]): each sends on `reached` and waits for one message on `release`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn hold_after_guards_for_tests(&self, count: usize) -> GuardHold {
        let (reached_tx, reached) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let armed = Armed { count, reached: reached_tx, release: Arc::new(std::sync::Mutex::new(release_rx)) };
        *self.guard_hold.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(armed);
        GuardHold { reached, release }
    }
}

/// The hold of [`Database::hold_after_guards_for_tests`].
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct GuardHold {
    /// One message for each held write, when it reaches the hold.
    pub reached: std::sync::mpsc::Receiver<()>,
    /// One message lets one held write go on.
    pub release: std::sync::mpsc::Sender<()>,
}

/// The armed hold of a database (`Database::guards_passed`); empty when no test armed it.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub(crate) struct GuardHolds(std::sync::Mutex<Option<Armed>>);

/// An armed hold: the writes that it still holds and its channels.
#[cfg(any(test, feature = "test-support"))]
struct Armed {
    count: usize,
    reached: std::sync::mpsc::Sender<()>,
    release: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
}

/// The check of the writer before the first op of a user's write: each row of `read`, as `authority` reads it, has the
/// `_version` that the guards read (`None`: no row, or a row that the user cannot read). `conn` is the open transaction
/// of the writer, so the check sees the last commit and no op of this write. A row that stays hidden from the user never
/// conflicts, so the answer says nothing of a hidden row; a row that becomes readable, or that changes while readable,
/// conflicts.
///
/// The reader of the guards (`get_on`, the read rule as SQL) and this check (`visible_to`, the read rule as `Expr::eval`
/// or as candidate SQL for a rule with `_exists`) must agree on "hidden", or a hidden row conflicts on each attempt
/// and the user gets `write_conflict` in place of `not_found`. `tests/expr_differential.rs` holds `Expr::eval` equal to
/// SQLite on every tree and row, and `tests/exists.rs` holds the SQL of `_exists` equal to a model.
///
/// # Errors
///
/// `write_conflict` for the first row that changed; `unknown_collection`, or a failed read.
pub(crate) fn check_guard_read(
    conn: &rusqlite::Connection,
    schema: &crate::Schema,
    authority: &crate::Authority,
    read: &[GuardedVersion],
) -> Result<(), WriteError> {
    for entry in read {
        let spec = schema.collections.get(&entry.collection).ok_or_else(|| WriteError::UnknownCollection(entry.collection.clone()))?;
        let stored = crate::database::read_row(conn, &entry.collection, spec, &entry.id)?;
        let row = crate::authority::visible_to(conn, schema, &entry.collection, spec, authority, stored)?;
        let now = row.and_then(|row| match row.get("_version") {
            Some(Value::Int(version)) => Some(*version),
            _ => None,
        });
        if now != entry.version {
            tracing::debug!(event = "write_conflict", collection = %entry.collection, "a row that a guard read changed before the writer");
            return Err(WriteError::WriteConflict { collection: entry.collection.clone(), id: entry.id.clone() });
        }
    }
    Ok(())
}

/// The `old` record of each op of a batch (see [`Database::guard_read`]), from the stored row of each op.
fn batch_olds(ops: &[Op], stored: impl Iterator<Item = Option<Row>>) -> Vec<Option<Row>> {
    let mut state: BTreeMap<(&CollectionName, RowId), Option<Row>> = BTreeMap::new();
    let mut olds = Vec::with_capacity(ops.len());
    for (op, stored) in ops.iter().zip(stored) {
        match op {
            Op::Insert { collection, row } => {
                olds.push(None);
                state.insert((collection, inserted_id(row)), Some(row.clone()));
            }
            Op::Update { collection, id, set } => {
                let now = state.entry((collection, id.clone())).or_insert(stored);
                olds.push(now.clone());
                if let Some(now) = now.as_mut() {
                    now.extend(set.iter().map(|(key, value)| (key.clone(), value.clone())));
                }
            }
            Op::Delete { collection, id } => {
                let now = state.entry((collection, id.clone())).or_insert(stored);
                olds.push(now.take());
            }
        }
    }
    olds
}
