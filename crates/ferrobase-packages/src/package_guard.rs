//! The write guard of a Rust package (plan dav-4, Task 3c): what a package gives in [`crate::rust_package::RustPackage::guard`],
//! and the adapter that puts it in the guard table of the database (`ferrobase_data::WriteGuards`).
//!
//! The guard gets the input of a JS guard (`hooks.guard`, spec 9.1) and runs where the JS guards run, after them, for a
//! user's write only. Its refusal has the shape of a JS guard's refusal: `rejected` with the reason, the message and the
//! field of the package. Each other failure fails the write closed (`server_error`).
//!
//! The core holds a guard to the collections of a package that the package may address now (ruling 9: its own, those of
//! its peers, and one that a data registry value names for it, such as `objects.collection` of a `dav.addressbooks`
//! entry), and never to a core collection: a package cannot refuse the writes of a collection that it cannot reach.
//! When the address cannot be decided (no pool runs, so the registry entries cannot be read), the write is covered and
//! fails closed. The guard reads through a handle of the writing user
//! with no write ([`PackageData`] as [`crate::rust_package::PackageContext::as_user`] gives it, with each write refused):
//! a read sees only what the rules let the user see.
use std::sync::Arc;

use ferrobase_data::{CollectionName, GuardedOp, HookError, Limit, Operation, Row, User, WriteError, WriteGuard};

use crate::package_data::PackageData;
use crate::rust_package::PackageContext;

/// One op as the guard of a Rust package gets it.
#[derive(Debug, Clone, Copy)]
pub struct GuardInput<'a> {
    /// The user of the write.
    pub user: &'a User,
    /// The address of the collection (`<package>/<name>`).
    pub collection: &'a str,
    /// The operation.
    pub operation: Operation,
    /// The row of an insert, or the fields of an update; `None` for a delete.
    pub values: Option<&'a Row>,
    /// The `old` record of a JS guard (`Database::guard_read`): `None` for an insert. For an update or a delete, the row
    /// as the earlier ops of the same batch left it (the values that they sent, before defaults and hooks); for the first
    /// op on an id, the stored row as the user reads it (`None` for no row and for a row that the user cannot read). Tell
    /// a new row by `operation`, not by `old` being `None`.
    pub old: Option<&'a Row>,
}

/// The refusal of the guard of a Rust package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardRefusal {
    /// The app's rule refuses the write: the client gets `rejected` with this reason, message and field, as for a
    /// `reject` of a JS guard. The texts are capped as those of a JS guard.
    Rejected {
        /// The stable reason code.
        reason: String,
        /// The message for the client. It must hold no value of a row that the user cannot read.
        message: String,
        /// The field at fault, when one is.
        field: Option<String>,
    },
    /// The guard could not decide (a read failed): the write fails closed with `server_error`. The text goes to the log
    /// only.
    Failed(String),
}

/// The guard of a Rust package on the writes of some collections.
pub trait RustGuard: Send + Sync {
    /// True when the guard checks the writes of `operation` on the collection `collection` (an address). It is called
    /// for each op of each user's write: it must be cheap and must not read rows.
    fn covers(&self, collection: &str, operation: Operation) -> bool;

    /// Checks one op that [`RustGuard::covers`] names. `data` is a handle of the writing user with no write.
    ///
    /// # Errors
    ///
    /// The refusal of the write.
    fn check(&self, data: &PackageData, input: &GuardInput<'_>) -> Result<(), GuardRefusal>;
}

/// The guard of a started package in the guard table of the database: the guard, with the context of the start.
pub struct PackageGuard {
    cx: Arc<PackageContext>,
    guard: Arc<dyn RustGuard>,
}

impl PackageGuard {
    /// The entry of `guard` of the package of `cx`.
    #[must_use]
    pub fn new(cx: Arc<PackageContext>, guard: Arc<dyn RustGuard>) -> PackageGuard {
        PackageGuard { cx, guard }
    }
}

impl WriteGuard for PackageGuard {
    /// The guard's own answer, and only for a collection of a package (never a core collection) that the package may
    /// address now. The address check reads no row (ruling 9 (b) reads the values of the registries of the current pool,
    /// one time for each generation). When the check cannot decide (no pool runs, for example when the server stops)
    /// or the context has no data parts, the guard's own answer decides, and [`PackageGuard::check`] fails the write
    /// closed.
    fn covers(&self, collection: &CollectionName, operation: Operation) -> bool {
        collection.package().is_some()
            && self.guard.covers(&collection.to_string(), operation)
            && self.cx.system().is_none_or(|reach| reach.may_address(collection) != Some(false))
    }

    fn check(&self, op: &GuardedOp<'_>) -> Result<(), WriteError> {
        let package = self.cx.package();
        // A context with no data parts cannot read for the guard, and an address that cannot be decided (no pool) cannot
        // be checked: the write fails closed.
        let data = self.cx.as_user(op.user.clone()).filter(|data| data.may_address(op.collection) == Some(true));
        let Some(data) = data else {
            tracing::error!(event = "rust_guard_failed", package = %package, collection = %op.collection, "a guard of a Rust package cannot check the write (no data handle or no pool); the write fails");
            return Err(WriteError::ServerError(format!("the guard of the package {package} cannot check the write")));
        };
        let address = op.collection.to_string();
        let input = GuardInput { user: op.user, collection: &address, operation: op.operation, values: op.values, old: op.old };
        match self.guard.check(&data.read_only(), &input) {
            Ok(()) => Ok(()),
            // The map of a JS guard's `reject` (the same caps); the limits name no time-out here.
            Err(GuardRefusal::Rejected { reason, message, field }) => Err(ferrobase_data::write_error(
                HookError::Rejected { reason, message, field },
                (Limit::Guard, Limit::HookWall),
                op.collection,
            )),
            Err(GuardRefusal::Failed(detail)) => {
                tracing::error!(event = "rust_guard_failed", package = %package, collection = %op.collection, operation = op.operation.as_str(), detail = %detail, "a guard of a Rust package failed; the write fails");
                Err(WriteError::ServerError(format!("the guard of the package {package} failed")))
            }
        }
    }
}
