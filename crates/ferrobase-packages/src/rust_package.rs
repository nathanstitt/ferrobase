//! The trait of a Rust package and what the binary gives it (spec 12.2, ruling 18 of plan 4b).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::TcpListener;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{PackageName, User};
use ferrobase_js::{PackageSecretError, PackageSecrets, Pool, RegistryAnswer, RegistryError, RegistryValue};
use zeroize::Zeroizing;

use crate::manifest::ManifestError;
use crate::rust::{PackageDecl, compile_rust};

/// A boxed future that is `Send`.
pub type PackageFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A failure of a Rust package.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct PackageError {
    /// A stable code.
    pub code: &'static str,
    /// What is wrong. It never holds the value of a secret.
    pub message: String,
}

/// The pool of the current generation, as a function: `None` while the server starts or stops.
pub type PoolSource = Arc<dyn Fn() -> Option<Arc<Pool>> + Send + Sync>;

/// What a Rust package can reach of the pool: the registrations and the packages. The pool has `attach_*` functions that
/// replace its stores (the secrets of the packages, the token key, files, mail, push); this handle has none of them, and it
/// does not give the `Pool` back. The secrets of a package are `PackageContext::secret`, which reads its own keys only.
///
/// ```compile_fail
/// fn replace(pool: ferrobase_packages::rust_package::PackagePool, secrets: std::sync::Arc<dyn ferrobase_js::PackageSecrets>) {
///     pool.attach_package_secrets(secrets);
/// }
/// ```
///
/// ```compile_fail
/// fn replace(pool: ferrobase_packages::rust_package::PackagePool) -> std::sync::Arc<ferrobase_js::Pool> {
///     pool.0
/// }
/// ```
///
/// The twin: what the handle gives compiles.
///
/// ```
/// fn read(pool: &ferrobase_packages::rust_package::PackagePool) -> u64 {
///     let _packages = pool.access();
///     pool.generation()
/// }
/// ```
#[derive(Clone)]
pub struct PackagePool(Arc<Pool>);

impl PackagePool {
    /// The installed packages and the peers of each.
    #[must_use]
    pub fn access(&self) -> Arc<ferrobase_data::PackageAccess> {
        self.0.access()
    }

    /// The number of the generation of the server code that the pool serves.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.0.generation().0
    }

    /// The values that the packages provide to the data registry `name`.
    ///
    /// # Errors
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a function registry.
    pub fn registry_data(&self, name: &str) -> Result<Vec<RegistryValue>, RegistryError> {
        self.0.registry_data(name)
    }

    /// Calls the entries of the function registry `name`.
    ///
    /// # Errors
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry(
        &self,
        name: &str,
        input: &serde_json::Value,
        caller: Option<&User>,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        self.0.call_registry(name, input, caller).await
    }
}

/// What the binary gives a Rust package (ruling 18).
pub struct PackageContext {
    package: PackageName,
    db: PackageDb,
    pool: PoolSource,
    settings: BTreeMap<String, Option<serde_json::Value>>,
    secrets: Arc<dyn PackageSecrets>,
    listeners: Mutex<BTreeMap<String, TcpListener>>,
}

impl PackageContext {
    /// A context of `package`. `listeners` holds the bound sockets by short name.
    #[must_use]
    pub fn new(
        package: PackageName,
        db: PackageDb,
        pool: PoolSource,
        settings: BTreeMap<String, Option<serde_json::Value>>,
        secrets: Arc<dyn PackageSecrets>,
        listeners: BTreeMap<String, TcpListener>,
    ) -> PackageContext {
        PackageContext { package, db, pool, settings, secrets, listeners: Mutex::new(listeners) }
    }

    /// The package.
    #[must_use]
    pub fn package(&self) -> &PackageName {
        &self.package
    }

    /// The database as this package sees it. Its calls block the thread: an async caller runs them in `spawn_blocking`.
    #[must_use]
    pub fn db(&self) -> &PackageDb {
        &self.db
    }

    /// The pool of the current generation, `None` while the server starts or stops. The handle reads only: a package cannot
    /// attach or replace a service of the pool.
    #[must_use]
    pub fn pool(&self) -> Option<PackagePool> {
        (self.pool)().map(PackagePool)
    }

    /// A setting by its short key: `None` for an unknown key or no value.
    #[must_use]
    pub fn setting(&self, key: &str) -> Option<&serde_json::Value> {
        self.settings.get(key)?.as_ref()
    }

    /// A secret by its short key, read at each call. The value is cleared when it drops.
    ///
    /// # Errors
    /// `PackageSecretError`.
    pub fn secret(&self, key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        self.secrets.get(&self.package, key)
    }

    /// The bound socket of the listener `name` (the short name), one time.
    #[must_use]
    pub fn take_listener(&self, name: &str) -> Option<TcpListener> {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).remove(name)
    }

    /// A span with the field `package`.
    #[must_use]
    pub fn span(&self) -> tracing::Span {
        tracing::info_span!("package", package = %self.package)
    }
}

/// Stops the services of a started package. The caller calls `stop`. A handle that drops with no `stop` (a later package
/// failed to start) must still leave no task: a package ties its tasks to the closure that it gives to `new`, so that
/// they end when the closure drops (for example with a guard that aborts its task).
pub struct PackageHandle {
    stop: Option<Box<dyn FnOnce() -> PackageFuture<'static, ()> + Send>>,
}

impl PackageHandle {
    /// A handle that runs `stop` once.
    #[must_use]
    pub fn new(stop: impl FnOnce() -> PackageFuture<'static, ()> + Send + 'static) -> PackageHandle {
        PackageHandle { stop: Some(Box::new(stop)) }
    }

    /// A package with no service.
    #[must_use]
    pub fn none() -> PackageHandle {
        PackageHandle { stop: None }
    }

    /// Stops the services and waits for them.
    pub async fn stop(self) {
        if let Some(stop) = self.stop {
            stop().await;
        }
    }
}

/// A Rust package (spec 12.2).
pub trait RustPackage: Send + Sync + 'static {
    /// Its declaration.
    fn decl(&self) -> &'static PackageDecl;

    /// The routes below `/api/<name>/` and the declared top-level paths, with full paths.
    fn router(&self, cx: &Arc<PackageContext>) -> axum::Router;

    /// Starts the services of an active package.
    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>>;
}

/// The Rust packages of a binary (ruling 6), a value of the app object.
#[derive(Clone, Default)]
pub struct RustPackages {
    packages: Vec<Arc<dyn RustPackage>>,
}

impl RustPackages {
    /// Checks each decl (`compile_rust`), that no name is given two times, and that each peer is in the list.
    ///
    /// # Errors
    /// The first `ManifestError`.
    pub fn new(packages: Vec<Arc<dyn RustPackage>>) -> Result<RustPackages, ManifestError> {
        let mut seen = BTreeSet::new();
        for package in &packages {
            let decl = package.decl();
            compile_rust(decl)?;
            if !seen.insert(decl.name) {
                return Err(ManifestError {
                    code: "manifest_name",
                    package: decl.name.to_string(),
                    file: format!("rust:{}", decl.crate_name),
                    field: "name".to_string(),
                    message: format!("the binary has two Rust packages named {}", decl.name),
                });
            }
        }
        // Spec 9.2: a Rust package depends on Rust packages of the binary only.
        for package in &packages {
            let decl = package.decl();
            if let Some((peer, _)) = decl.peer_versions.iter().find(|(peer, _)| !seen.contains(peer)) {
                return Err(ManifestError {
                    code: "manifest_peers",
                    package: decl.name.to_string(),
                    file: format!("rust:{}", decl.crate_name),
                    field: format!("peerVersions.{peer}"),
                    message: format!("the peer {peer} is not a Rust package of the binary; a Rust package needs Rust packages only"),
                });
            }
        }
        Ok(RustPackages { packages })
    }

    /// The package `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&Arc<dyn RustPackage>> {
        self.packages.iter().find(|package| package.decl().name == name)
    }

    /// The names of the packages, in the order of the list.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.packages.iter().map(|package| package.decl().name)
    }

    /// A copy without `name` (for the test seam of Task 5). It does not run the check of [`RustPackages::new`] (a peer
    /// that is a Rust package of the list): a package that needs `name` stays in the copy, and the set check of the app
    /// then reports `peer_missing`.
    #[must_use]
    pub fn without(&self, name: &str) -> RustPackages {
        RustPackages { packages: self.packages.iter().filter(|package| package.decl().name != name).cloned().collect() }
    }
}
