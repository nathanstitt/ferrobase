//! The offboard source of an instance (plan offboard, F6, F7, F11): where the steps of a user delete come from. Each
//! backend sets it on its auth service, so that `serve`, `dev` and the seed runs delete users; the CLI with no server sets
//! none. It gives the steps of the Rust packages that started on the backend.
use std::{
    collections::BTreeMap,
    sync::{Arc, PoisonError, RwLock},
};

use ferrobase_data::{Busy, OffboardPlan, OffboardSource, PackageName, package_scope::PackageScope};
use ferrobase_packages::{offboard::rust_offboard_steps, rust_package::RustPackages};

/// The Rust packages of a backend that started, each with the scope of its start: the start of the Rust packages adds
/// each package that started, and the stop of a package takes it away. A clone shares the table: it is a field of the
/// backend, not a state of the process, so a new backend of `dev` starts with no package of the old one.
#[derive(Clone, Default)]
pub struct StartedPackages {
    table: Arc<RwLock<BTreeMap<PackageName, Arc<PackageScope>>>>,
}

impl StartedPackages {
    /// Adds `package`, which started with `scope`.
    pub(crate) fn add(&self, package: &PackageName, scope: Arc<PackageScope>) {
        self.table.write().unwrap_or_else(PoisonError::into_inner).insert(package.clone(), scope);
    }

    /// Takes away `package`, which stops.
    pub(crate) fn remove(&self, package: &PackageName) {
        self.table.write().unwrap_or_else(PoisonError::into_inner).remove(package);
    }

    /// The started packages now, each with its scope.
    pub(crate) fn snapshot(&self) -> BTreeMap<PackageName, Arc<PackageScope>> {
        self.table.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The offboard source of an instance: the steps of the Rust packages of the app that started on the backend.
pub(crate) struct InstanceOffboard {
    packages: RustPackages,
    started: StartedPackages,
}

impl InstanceOffboard {
    /// The source of the Rust packages `packages` of the app, of which `started` holds the started ones.
    pub(crate) fn new(packages: RustPackages, started: StartedPackages) -> InstanceOffboard {
        InstanceOffboard { packages, started }
    }
}

impl OffboardSource for InstanceOffboard {
    fn plan(&self) -> Result<OffboardPlan, Busy> {
        Ok(OffboardPlan { session: None, rust: rust_offboard_steps(&self.packages, &self.started.snapshot()) })
    }
}
