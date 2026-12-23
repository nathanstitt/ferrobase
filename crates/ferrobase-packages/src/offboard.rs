//! The offboard steps of the Rust packages (plan offboard, D3, F5, F6, F11 and rulings C2, C3, C5, C6): what a package
//! gets in [`RustPackage::offboard_before`] and [`RustPackage::offboard`], and the steps of the started packages for one
//! user delete.
use std::{collections::BTreeMap, sync::Arc};

use ferrobase_data::{
    OffboardCounts, OffboardInput, OffboardPhase, OffboardTarget, OffboardTx, OffboardUser, Op, PackageName, Row, RustStep, User,
    WriteError, package_scope::PackageScope,
};
use rusqlite::Connection;

use crate::rust_package::{RustPackage, RustPackages};

/// What an offboard step of a Rust package gets: the parties and the marks of the delete, and the transaction of the
/// delete in the scope of the package. It is the only database handle that a step may use (see
/// [`RustPackage::offboard`]).
pub struct OffboardContext<'c, 't> {
    tx: &'c mut OffboardTx<'t>,
    input: &'c OffboardInput,
}

impl<'c, 't> OffboardContext<'c, 't> {
    /// The context of one step.
    #[must_use]
    pub fn new(tx: &'c mut OffboardTx<'t>, input: &'c OffboardInput) -> OffboardContext<'c, 't> {
        OffboardContext { tx, input }
    }

    /// The package of the step.
    #[must_use]
    pub fn package(&self) -> &PackageName {
        self.tx.package()
    }

    /// The leaver, as the users row was before the delete.
    #[must_use]
    pub fn user(&self) -> &OffboardUser {
        &self.input.user
    }

    /// The new owner of the leaver's rows; `None` when the delete keeps the rows (always for a self-delete).
    #[must_use]
    pub fn to(&self) -> Option<&OffboardTarget> {
        self.input.to.as_ref()
    }

    /// The user who deletes; `None` for the CLI and the system.
    #[must_use]
    pub fn actor(&self) -> Option<&User> {
        self.input.actor.as_ref()
    }

    /// The options of the request, which core does not read; empty when the request has none.
    #[must_use]
    pub fn options(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.input.options
    }

    /// True for a dry run: the transaction rolls back at the end.
    #[must_use]
    pub fn dry_run(&self) -> bool {
        self.input.dry_run
    }

    /// True when the leaver deletes their own account.
    #[must_use]
    pub fn self_delete(&self) -> bool {
        self.input.self_delete
    }

    /// Reads on the transaction with the layer of the package ([`OffboardTx::read`]). Use bound parameters for each value.
    ///
    /// # Errors
    ///
    /// `package_scope` for a refused statement, and `storage` for a failure of SQLite. Each such error fails the delete,
    /// also when the step ignores it.
    pub fn read<T>(&mut self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, WriteError> {
        self.tx.read(work)
    }

    /// Applies `ops` in order, all or none, with full authority, on the collections that the package can address
    /// ([`OffboardTx::write`]).
    ///
    /// # Errors
    ///
    /// `package_scope` for a collection that the package cannot address (the delete then fails), and the error of the
    /// first op that fails.
    pub fn write(&mut self, ops: Vec<Op>) -> Result<Vec<Row>, WriteError> {
        self.tx.write(ops)
    }
}

/// The offboard steps of the started Rust packages: for each package of `packages` that `started` names, with the scope
/// of its start, one step for each phase. A package that did not start (inactive, failed or stopped) has no step
/// (ruling F11).
#[must_use]
pub fn rust_offboard_steps(packages: &RustPackages, started: &BTreeMap<PackageName, Arc<PackageScope>>) -> Vec<RustStep> {
    started
        .iter()
        .filter_map(|(name, scope)| packages.find(name.as_str()).map(|package| (package, scope)))
        .flat_map(|(package, scope)| [OffboardPhase::Before, OffboardPhase::Main].map(|phase| step(package, scope, phase)))
        .collect()
}

/// The step of `package` in `phase`.
fn step(package: &Arc<dyn RustPackage>, scope: &Arc<PackageScope>, phase: OffboardPhase) -> RustStep {
    let rust = package.clone();
    RustStep {
        package: scope.package.clone(),
        phase,
        scope: scope.clone(),
        run: Box::new(move |tx: &mut OffboardTx<'_>, input: &OffboardInput| -> Result<OffboardCounts, _> {
            let mut cx = OffboardContext::new(tx, input);
            match phase {
                OffboardPhase::Before => rust.offboard_before(&mut cx),
                OffboardPhase::Main => rust.offboard(&mut cx),
            }
        }),
    }
}
