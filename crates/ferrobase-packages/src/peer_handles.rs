//! Typed peer handles (spec 8.4, rulings 14 and 15 of plan mail-1b): a Rust package gives values by their type
//! ([`crate::rust_package::RustPackage::handles`]), and another package takes one by type and package name
//! ([`crate::rust_package::PackagePool::handle`]). The iTIP link between `mail` and `dav` uses it ([`crate::itip`]).

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

/// The typed handles that one package gives: at most one value for each type `Arc<T>`.
#[derive(Default)]
pub struct PackageHandles {
    /// Each value is an `Arc<T>`, under the `TypeId` of `Arc<T>`.
    by_type: BTreeMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl PackageHandles {
    /// The same handles with `handle` as the value of the type `T`. A second value of the same `T` replaces the first.
    #[must_use]
    pub fn with<T: ?Sized + Send + Sync + 'static>(mut self, handle: Arc<T>) -> PackageHandles {
        self.by_type.insert(TypeId::of::<Arc<T>>(), Box::new(handle));
        self
    }

    /// The value of the type `T`, `None` when the package gives none.
    #[must_use]
    pub fn get<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.by_type.get(&TypeId::of::<Arc<T>>())?.downcast_ref::<Arc<T>>().cloned()
    }
}

/// The handles of the started packages, by package name (ruling 14). The binary puts the handles of a package in it after
/// the package started, and removes them before the package stops. Each context of one start shares one table; no
/// `static` holds it.
#[derive(Clone, Default)]
pub struct HandleTable {
    packages: Arc<RwLock<BTreeMap<String, PackageHandles>>>,
}

impl HandleTable {
    /// Puts the handles of the started package `package` in the table, in place of earlier ones.
    pub fn insert(&self, package: &str, handles: PackageHandles) {
        self.packages.write().unwrap_or_else(PoisonError::into_inner).insert(package.to_owned(), handles);
    }

    /// Removes the handles of `package` (it stops). False when the table had none.
    pub fn remove(&self, package: &str) -> bool {
        self.packages.write().unwrap_or_else(PoisonError::into_inner).remove(package).is_some()
    }

    /// Removes the handles of each package (each package stops).
    pub fn clear(&self) {
        self.packages.write().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// The value of the type `T` that `package` gives, `None` when `package` has no entry or gives no such value.
    #[must_use]
    pub fn get<T: ?Sized + Send + Sync + 'static>(&self, package: &str) -> Option<Arc<T>> {
        self.packages.read().unwrap_or_else(PoisonError::into_inner).get(package)?.get::<T>()
    }

    /// True when `package` has an entry.
    #[must_use]
    pub fn contains(&self, package: &str) -> bool {
        self.packages.read().unwrap_or_else(PoisonError::into_inner).contains_key(package)
    }
}
