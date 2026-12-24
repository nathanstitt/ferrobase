//! The write guards of Rust packages (plan dav-4, Task 3c): the seam that lets a Rust package refuse a user's write to a
//! collection, as a JS guard (`hooks.guard`, spec 9.1) does.
//!
//! A guard runs where the JS guards run and after them: before the transaction for a batch of a user (a client batch, a
//! write of a Rust package's user handle, a `db.as(user)` write of a call, the write of a function's caller), and inside
//! the transaction for a write of `tx.as(user)` or of a hook's `db.as(user)`. It runs only for a user's op: a system
//! write (a seed, a migration, a job with full authority, the demo reset) runs no guard, as no JS guard runs for it. It
//! gets the input of a JS guard: the user, the origin, the collection, the operation, the new values and the stored row
//! as the user reads it (`None` for an insert, for no row and for a row that the user cannot read). Its refusal is the
//! refusal of the write, in the shape of a JS guard's refusal ([`WriteError::Rejected`]).
//!
//! The table belongs to one database ([`Database::write_guards`]), so two databases of one process never share it. A
//! guard is called with no lock of the table held. A guard that panics fails the write closed with `server_error`.
use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, PoisonError, RwLock};

use crate::{CollectionName, Database, Op, Operation, Origin, PackageName, QueryError, Row, RowId, User, Value, WriteError};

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
    /// The stored row as the user reads it: `None` for an insert, for no row and for a row that the user cannot read.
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

    /// True when a guard covers an op of `ops`: the writer of the batch then reads the stored rows for the guards.
    #[must_use]
    pub fn covers(&self, ops: &[Op]) -> bool {
        let guards = self.snapshot();
        !guards.is_empty()
            && ops.iter().any(|op| {
                let (collection, operation) = (collection_of(op), Operation::of(op));
                guards.iter().any(|guard| guard.covers(collection, operation))
            })
    }

    /// Runs the guards of each op of a user's batch, in op order and in package-name order for one op. `old` holds the
    /// stored row of each op as [`Database::guard_olds`] gives it.
    ///
    /// # Errors
    ///
    /// The first refusal.
    pub fn check_batch(&self, user: &User, origin: &Origin, ops: &[Op], old: &[Option<Row>]) -> Result<(), WriteError> {
        let guards = self.snapshot();
        if guards.is_empty() {
            return Ok(());
        }
        for (place, op) in ops.iter().enumerate() {
            let values = match op {
                Op::Insert { row, .. } => Some(row),
                Op::Update { set, .. } => Some(set),
                Op::Delete { .. } => None,
            };
            let old = old.get(place).and_then(Option::as_ref);
            let guarded = GuardedOp { user, origin, collection: collection_of(op), operation: Operation::of(op), values, old };
            check_with(&guards, &guarded)?;
        }
        Ok(())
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

/// Runs each guard of `guards` that covers `guarded`. A panic of a guard fails the write (fail closed).
fn check_with(guards: &[Arc<dyn WriteGuard>], guarded: &GuardedOp<'_>) -> Result<(), WriteError> {
    let (collection, operation) = (guarded.collection, guarded.operation);
    for guard in guards.iter().filter(|guard| guard.covers(collection, operation)) {
        match std::panic::catch_unwind(AssertUnwindSafe(|| guard.check(guarded))) {
            Ok(result) => result?,
            Err(_) => {
                tracing::error!(event = "rust_guard_failed", collection = %collection, operation = operation.as_str(), "a guard of a Rust package panicked; the write fails");
                return Err(WriteError::ServerError(format!(
                    "collection \"{collection}\", {}: a guard of a Rust package failed",
                    operation.as_str()
                )));
            }
        }
    }
    Ok(())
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

    /// The `old` record of each op of a user's batch for its guards (spec 9.1): `None` for an insert, and the stored row
    /// as `user` reads it for an update and a delete (`None` for no row and for a row that `user` cannot read).
    ///
    /// # Errors
    ///
    /// The error of the read.
    pub fn guard_olds(&self, user: &User, ops: &[Op]) -> Result<Vec<Option<Row>>, QueryError> {
        let ids: Vec<(CollectionName, RowId)> = ops
            .iter()
            .map(|op| match op {
                Op::Insert { collection, row } => {
                    let id = match row.get("id") {
                        Some(Value::Text(id)) => id.clone(),
                        _ => String::new(),
                    };
                    (collection.clone(), RowId::from(id))
                }
                Op::Update { collection, id, .. } | Op::Delete { collection, id } => (collection.clone(), id.clone()),
            })
            .collect();
        let stored = self.stored_rows(user, &ids)?;
        Ok(ops.iter().zip(stored).map(|(op, row)| if matches!(op, Op::Insert { .. }) { None } else { row }).collect())
    }
}
