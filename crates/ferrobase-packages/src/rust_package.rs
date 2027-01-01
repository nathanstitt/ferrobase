//! The trait of a Rust package and what the binary gives it (spec 12.2, ruling 18 of plan 4b).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::TcpListener;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};

use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::seed::{SeedSource, seed_row_id};
use ferrobase_data::{Clock, CollectionName, Database, OffboardCounts, OffboardError, PackageName, User, WriteError};
use ferrobase_js::seed::{SeedEnv, SeedFuture, SeedRunInfo, SeedServiceError, SeedServices, SeedUser, SeedUserArgs};
use ferrobase_js::{PackageSecretError, PackageSecrets, Pool, RegistryAnswer, RegistryError, RegistryValue};
use zeroize::Zeroizing;

use ferrobase_listen::{Accept, ConnThrottle, Handler, ListenError, ListenLimits, Listener, MailTls, TlsMode};

use crate::supervisor::{NoSupervisor, Supervisor};

use crate::manifest::ManifestError;
use crate::offboard::OffboardContext;
use crate::package_auth::{BearerCaller, PackageAuth};
use crate::package_channels::{PackageChannels, RustChannel};
use crate::package_convert::PackageConvert;
use crate::package_data::{DataParts, EntryCache, PackageChanges, PackageData, PackageFiles};
use crate::package_handles::{Follow, PackageMac, PackagePush, PackageSeal, PackageUsers};
use crate::package_rpc::RustFunction;
use crate::package_tls::PackageTls;
use crate::package_yjs::{PackageYjs, RustYjsTrigger, YjsServices};
use crate::peer_handles::{HandleTable, PackageHandles};
use crate::rust::{PackageDecl, compile_rust};
use crate::shared_path::SharedPath;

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
/// ```compile_fail,E0599
/// fn replace(pool: ferrobase_packages::rust_package::PackagePool, secrets: std::sync::Arc<dyn ferrobase_js::PackageSecrets>) {
///     pool.attach_package_secrets(secrets);
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn replace(pool: ferrobase_packages::rust_package::PackagePool) -> std::sync::Arc<ferrobase_js::Pool> {
///     pool.pool
/// }
/// ```
///
/// A package reads the handle table through [`PackagePool::handle`] only: it cannot put or remove an entry.
///
/// ```compile_fail,E0616
/// fn replace(pool: ferrobase_packages::rust_package::PackagePool) -> ferrobase_packages::peer_handles::HandleTable {
///     pool.handles
/// }
/// ```
///
/// The twin: what the handle gives compiles.
///
/// ```
/// fn read(pool: &ferrobase_packages::rust_package::PackagePool) -> u64 {
///     let _packages = pool.access();
///     let _receiver = pool.handle::<dyn ferrobase_packages::itip::ItipReceiver>("dav");
///     pool.generation()
/// }
/// ```
#[derive(Clone)]
pub struct PackagePool {
    pool: Arc<Pool>,
    handles: HandleTable,
}

impl PackagePool {
    /// For the binary: the handle of `pool` that it gives to a package, with the peer handles of the start in `handles`.
    #[must_use]
    pub fn of(pool: Arc<Pool>, handles: HandleTable) -> PackagePool {
        PackagePool { pool, handles }
    }

    /// The installed packages and the peers of each.
    #[must_use]
    pub fn access(&self) -> Arc<ferrobase_data::PackageAccess> {
        self.pool.access()
    }

    /// The number of the generation of the server code that the pool serves. Each new pool counts from 0 again: a cache of
    /// a package keys on [`PackagePool::pool_key`] and this number together.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.pool.generation().0
    }

    /// The typed handle `T` that the Rust package `package` gives (ruling 14). `None` when `package` is not installed, is
    /// inactive, failed to start, stopped, is a JS package, or gives no `T`. A handle is there only after its package
    /// started: a package asks again at each use, and keeps no handle after the use.
    #[must_use]
    pub fn handle<T: ?Sized + Send + Sync + 'static>(&self, package: &str) -> Option<Arc<T>> {
        self.handles.get::<T>(package)
    }

    /// The identity of this pool. A live operation makes a new pool, and two pools never have keys that are the same.
    #[must_use]
    pub fn pool_key(&self) -> PoolKey {
        PoolKey(Arc::downgrade(&self.pool))
    }

    /// The values that the packages provide to the data registry `name`.
    ///
    /// # Errors
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a function registry.
    pub fn registry_data(&self, name: &str) -> Result<Vec<RegistryValue>, RegistryError> {
        self.pool.registry_data(name)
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
        self.pool.call_registry(name, input, caller).await
    }

    /// Calls the entries of the function registry `name`; the log line of a failed entry holds no text that the entry
    /// made (`Pool::call_registry_withheld`). For a registry whose input holds private data.
    ///
    /// # Errors
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry_withheld(
        &self,
        name: &str,
        input: &serde_json::Value,
        caller: Option<&User>,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        self.pool.call_registry_withheld(name, input, caller).await
    }

    /// Calls the entries of the function registry `name` that `package` gave (`Pool::call_registry_of`).
    ///
    /// # Errors
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a data registry.
    pub async fn call_registry_of(
        &self,
        name: &str,
        package: &PackageName,
        input: &serde_json::Value,
        caller: Option<&User>,
    ) -> Result<Vec<RegistryAnswer>, RegistryError> {
        self.pool.call_registry_of(name, package, input, caller).await
    }
}

/// The identity of one pool ([`PackagePool::pool_key`]): an opaque value that holds a weak reference to the pool. The weak
/// reference keeps the allocation, so a later pool can never have the address of a pool that a key names. It gives no
/// access to the pool.
#[derive(Clone)]
pub struct PoolKey(Weak<Pool>);

impl PoolKey {
    /// True when both keys name the same pool.
    #[must_use]
    pub fn same(&self, other: &PoolKey) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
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
    auth: Option<PackageAuth>,
    data: Option<DataParts>,
    entries: Arc<EntryCache>,
    bound: Mutex<BTreeMap<String, BoundListener>>,
    tls: Option<PackageTls>,
    channels: Option<PackageChannels>,
    seal: Option<PackageSeal>,
    mac: Option<PackageMac>,
    users: Option<PackageUsers>,
    push: Option<PackagePush>,
    /// The database of [`PackageContext::follow`].
    follow: Option<Arc<Database>>,
    /// The typed handles of the started packages, shared by each context of one start (ruling 14).
    handles: HandleTable,
    convert: Option<PackageConvert>,
    yjs: Option<YjsServices>,
    /// The supervisor of the server: the events of the package go to it (plan 9-1, ruling 22).
    supervisor: Arc<dyn Supervisor>,
    /// The value of the core key `supervisor.verifyName` (plan 9-3, Q9), when the settings set it.
    verify_name: Option<String>,
}

/// A bound listener: its sources of connections, its mode, its TLS configuration and its throttle. A listener that the
/// `/plain` form binds has the mode `Plain` and no `MailTls`. In an org of a shard (plan 9-1, ruling 20), each listener
/// that the package declares is a bound listener with no socket and one channel source in `accepts`, in the mode `Plain`:
/// the supervisor ends the TLS in front of it. A connection of an `Implicit` listener carries a `FrontTls`; a connection
/// of a `None` or `StartTls` listener is plain (and a `StartTls` listener of a shard cannot start TLS).
///
/// Serve it with [`BoundListener::serve`], which serves both kinds of source.
pub struct BoundListener {
    /// One socket for each bound address.
    pub sockets: Vec<TcpListener>,
    /// The sources of connections that are not sockets of this process (the listener socket of a shard).
    pub accepts: Vec<Box<dyn Accept>>,
    /// The mode of the listener.
    pub mode: TlsMode,
    /// The TLS configuration, `None` for the mode `Plain`.
    pub tls: Option<MailTls>,
    /// The throttle of the new connections.
    pub throttle: Arc<dyn ConnThrottle>,
}

impl BoundListener {
    /// Serves each socket and each source of the listener with `limits` and `handler`, as [`Listener::serve`]; `stop`
    /// stops it as there. Call it inside a Tokio runtime.
    ///
    /// # Errors
    /// The errors of [`Listener::serve`]: `Socket` when there is no runtime or a socket cannot be used; `NoTls` for an
    /// `Implicit` listener with no `MailTls`.
    pub fn serve(
        self,
        limits: ListenLimits,
        handler: Arc<dyn Handler>,
        stop: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Listener, ListenError> {
        let BoundListener { sockets, mut accepts, mode, tls, throttle } = self;
        if mode == TlsMode::Implicit && tls.is_none() {
            return Err(ListenError::NoTls);
        }
        for socket in sockets {
            accepts.push(Listener::tcp_accept(socket)?);
        }
        Ok(Listener::serve_from(accepts, mode, tls, limits, throttle, handler, stop))
    }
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
        PackageContext {
            package,
            db,
            pool,
            settings,
            secrets,
            listeners: Mutex::new(listeners),
            auth: None,
            data: None,
            entries: Arc::new(EntryCache::default()),
            bound: Mutex::default(),
            tls: None,
            channels: None,
            seal: None,
            mac: None,
            users: None,
            push: None,
            follow: None,
            handles: HandleTable::default(),
            convert: None,
            yjs: None,
            supervisor: Arc::new(NoSupervisor),
            verify_name: None,
        }
    }

    /// The same context with the supervisor of the server (plan 9-1, ruling 22).
    #[must_use]
    pub fn with_supervisor(mut self, supervisor: Arc<dyn Supervisor>) -> PackageContext {
        self.supervisor = supervisor;
        self
    }

    /// The supervisor of the server: a package sends it a `Claim` when it verifies a name (a mail domain), and a
    /// `Release` when it gives the name up. A server with no supervisor (`serve`) drops each event.
    #[must_use]
    pub fn supervisor(&self) -> Arc<dyn Supervisor> {
        Arc::clone(&self.supervisor)
    }

    /// The same context with the value `name` of the core key `supervisor.verifyName` (plan 9-3, Q9).
    #[must_use]
    pub fn with_verify_name(mut self, name: Option<String>) -> PackageContext {
        self.verify_name = name;
        self
    }

    /// The name that a DNS proof of a custom name must point to (the core key `supervisor.verifyName`, plan 9-3, Q9): a
    /// CNAME to it, or the TXT text `ferrobase-verify=<it>` at `_ferrobase.<name>`. In a shard the supervisor (the
    /// router) sets the key, and a plan cannot set it. In plain `serve` it comes from the settings like each other key
    /// (an env variable or a settings file of the operator can set it); `None` when nothing sets it.
    #[must_use]
    pub fn verify_name(&self) -> Option<&str> {
        self.verify_name.as_deref()
    }

    /// The same context with the bound listeners, by short name.
    #[must_use]
    pub fn with_bound(mut self, bound: BTreeMap<String, BoundListener>) -> PackageContext {
        self.bound = Mutex::new(bound);
        self
    }

    /// The bound listener `name` (the short name), one time.
    ///
    /// In an org of a shard, take each bound listener before `start` returns: after `start`, a declared listener that
    /// the package did not take refuses the open with `listener_in_shard` (plan 9-1, ruling 20).
    #[must_use]
    pub fn take_bound(&self, name: &str) -> Option<BoundListener> {
        self.bound.lock().unwrap_or_else(PoisonError::into_inner).remove(name)
    }

    /// The same context with the names handle of the TLS service.
    #[must_use]
    pub fn with_tls(mut self, tls: PackageTls) -> PackageContext {
        self.tls = Some(tls);
        self
    }

    /// The names handle of the TLS service, `None` when TLS is off.
    #[must_use]
    pub fn tls(&self) -> Option<&PackageTls> {
        self.tls.as_ref()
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
        (self.pool)().map(|pool| PackagePool { pool, handles: self.handles.clone() })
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

/// What the seed of a Rust package gets (spec 12.2, 15; plan 4d, ruling 37). The seed run starts no Rust package and binds no
/// listener, and this context holds no pool: a seed cannot call a registry (`PackagePool::call_registry`), so it cannot wait
/// for a call of the serial seed pool that waits for it.
///
/// ```compile_fail,E0599
/// fn pool(cx: &ferrobase_packages::rust_package::SeedContext) {
///     let _ = cx.pool();
/// }
/// ```
///
/// The twin: what the context gives compiles.
///
/// ```
/// fn read(cx: &ferrobase_packages::rust_package::SeedContext) -> Option<String> {
///     let _db = cx.db();
///     cx.id("item-1")
/// }
/// ```
///
/// The database calls block the thread: an async seed runs them in `spawn_blocking` with a clone of the context. When the
/// seed ends (it returns, fails or meets `seed.limitMs`), each later [`SeedContext::put`] fails with `seed_ended`, and the run
/// waits until each clone of the context is dropped before it goes on: a blocking work must stop at that failure (or at
/// [`SeedContext::is_ended`]) and drop its clone. A clone of `db()` that the work holds apart from the context is not
/// waited for.
#[derive(Clone)]
pub struct SeedContext {
    package: PackageName,
    db: PackageDb,
    database: Arc<Database>,
    run: SeedRunInfo,
    seed: Arc<SeedSource>,
    services: Arc<dyn SeedServices>,
    /// The files service of the run (plan mail-2, ruling 32): `None` until the run gives it with [`SeedContext::with_files`].
    files: Option<PackageFiles>,
    /// Set by the run when the seed ends.
    ended: Arc<AtomicBool>,
    /// One sender for each clone: the run's [`SeedEnd::wait_stopped`] ends when the last clone drops. It never sends.
    _live: mpsc::Sender<()>,
    /// The test seam of the limit: [`SeedContext::at_limit_for_tests`] fires it.
    #[cfg(feature = "test-support")]
    at_limit: Arc<tokio::sync::Notify>,
}

/// The run's side of a [`SeedContext`]: it ends the seed and waits for the clones of the context.
pub struct SeedEnd {
    ended: Arc<AtomicBool>,
    live: mpsc::Receiver<()>,
    #[cfg(feature = "test-support")]
    at_limit: Arc<tokio::sync::Notify>,
}

impl SeedEnd {
    /// Ends the seed: each later put of each clone fails with `seed_ended`.
    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
    }

    /// Blocks until each clone of the context is dropped. Blocking: call it on a blocking thread.
    pub fn wait_stopped(self) {
        // `recv` fails only when each sender (each clone) is gone; no clone sends.
        while self.live.recv().is_ok() {}
    }

    /// A future that ends when a clone of the context calls [`SeedContext::at_limit_for_tests`], also when that call came
    /// first (feature `test-support`). It holds no borrow of the end, whose receiver is not `Sync`.
    #[cfg(feature = "test-support")]
    pub fn at_limit_for_tests(&self) -> impl Future<Output = ()> + Send + 'static {
        let at_limit = self.at_limit.clone();
        async move { at_limit.notified().await }
    }
}

impl SeedContext {
    /// A context of the seed of `package` in the run `run`, and the run's end of it.
    #[must_use]
    pub fn new(
        package: PackageName,
        db: PackageDb,
        database: Arc<Database>,
        run: SeedRunInfo,
        seed: Arc<SeedSource>,
        services: Arc<dyn SeedServices>,
    ) -> (SeedContext, SeedEnd) {
        let ended = Arc::new(AtomicBool::new(false));
        let (live, receiver) = mpsc::channel();
        #[cfg(feature = "test-support")]
        let at_limit = Arc::new(tokio::sync::Notify::new());
        let cx = SeedContext {
            package,
            db,
            database,
            run,
            seed,
            services,
            files: None,
            ended: ended.clone(),
            _live: live,
            #[cfg(feature = "test-support")]
            at_limit: at_limit.clone(),
        };
        let end = SeedEnd {
            ended,
            live: receiver,
            #[cfg(feature = "test-support")]
            at_limit,
        };
        (cx, end)
    }

    /// Tells the run that this seed meets its limit now, when the run waits on this seam in place of the timer of
    /// `seed.limitMs` (`ferrobase-test seed-run --test-seed-limit-on-signal`; feature `test-support`). A run on the timer
    /// does not read it.
    #[cfg(feature = "test-support")]
    pub fn at_limit_for_tests(&self) {
        // A permit: a call before the run waits is not lost.
        self.at_limit.notify_one();
    }

    /// The context with the files service of the run (plan mail-2, ruling 32).
    #[must_use]
    pub fn with_files(self, files: PackageFiles) -> SeedContext {
        SeedContext { files: Some(files), ..self }
    }

    /// The files service of the run; `None` when the run gave none. A seed that stores files treats `None` as a failure,
    /// not as a skip.
    #[must_use]
    pub fn files(&self) -> Option<&PackageFiles> {
        self.files.as_ref()
    }

    /// True after the seed ended: a blocking work stops and drops its clone.
    #[must_use]
    pub fn is_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// The package.
    #[must_use]
    pub fn package(&self) -> &PackageName {
        &self.package
    }

    /// The database as the package sees it, for its private tables (the rows of a private table are not in `_seeded`: no user
    /// can write them, and the seed cleans them itself). A collection row goes through [`SeedContext::put`]. Its calls block.
    #[must_use]
    pub fn db(&self) -> &PackageDb {
        &self.db
    }

    /// The environment of the run.
    #[must_use]
    pub fn env(&self) -> &SeedEnv {
        &self.run.env
    }

    /// The anchor day of the seed clock of the run, `YYYY-MM-DD`: `ctx.clock.day` of a JS seed (plan seed dates, ruling 10).
    #[must_use]
    pub fn clock_day(&self) -> &str {
        &self.run.clock.day
    }

    /// `seed.utcOffsetMinutes` of the run: `ctx.clock.utcOffsetMinutes` of a JS seed. Midnight of the anchor day is UTC
    /// midnight minus this number of minutes.
    #[must_use]
    pub fn utc_offset_minutes(&self) -> i16 {
        self.run.clock.utc_offset_minutes
    }

    /// `ctx.id(key)` of the package (ruling 31): the same id at each run of this package and environment. `None` for a key that
    /// is empty, above 200 bytes or holds a control character.
    #[must_use]
    pub fn id(&self, key: &str) -> Option<String> {
        seed_row_id(self.package.as_str(), self.run.env.as_str(), key)
    }

    /// A ULID of the seed source (ruling 34): one tick of the clock, 10 bytes of the stream of this package.
    #[must_use]
    pub fn new_id(&self) -> String {
        self.seed.new_id(self.package.as_str())
    }

    /// The time of the seed clock in ms; each read adds one tick (ruling 4).
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.seed.clock().tick()
    }

    /// Fills `bytes` from the stream of this package.
    pub fn fill(&self, bytes: &mut [u8]) {
        self.seed.fill(self.package.as_str(), bytes);
    }

    /// The reentrant write of a collection row (ruling 37): in one writer transaction, the owned check of (`collection`, `id`)
    /// for (package, env), then `work(tx, exists)` in the scope of the package, then the mark. `work` writes with static SQL
    /// (`INSERT` when `exists` is false, `UPDATE ... WHERE id = ?1` when it is true) the row `id`. A put that leaves the values of
    /// the row as they were changes only the mark. Blocking: call it on a blocking thread.
    ///
    /// # Errors
    /// `seed_ended` (the seed ended; nothing is written), `seed_row_not_seeded` (the row exists and is not owned; rolled
    /// back), `seed_put_no_row` (after `work`, no row has the id `id`; rolled back), `unknown_collection`,
    /// `collection_not_a_peer`, `package_scope`, the `WriteError` of `work`.
    pub fn put(
        &self,
        collection: &str,
        id: &str,
        work: impl FnOnce(&rusqlite::Transaction<'_>, bool) -> Result<(), WriteError> + Send + 'static,
    ) -> Result<(), WriteError> {
        if self.is_ended() {
            return Err(WriteError::SeedPut { code: SEED_ENDED, message: format!("the seed of {} ended; stop its work", self.package) });
        }
        let name = CollectionName::parse(collection).map_err(|_| WriteError::SeedPut {
            code: "unknown_collection",
            message: "the address of a collection is `<package>/<collection>`".to_string(),
        })?;
        self.database.seed_put(self.run.env.as_str(), self.run.run, &name, id, self.db.scope(), work)
    }

    /// Creates the user, or sets a user of this seed back (ruling 12): the same service as `ctx.users.create` of a JS seed.
    /// After the end of the seed it fails with `seed_ended`.
    pub fn create_user(&self, args: SeedUserArgs) -> SeedFuture<Result<SeedUser, SeedServiceError>> {
        if self.is_ended() {
            let error = SeedServiceError::new(SEED_ENDED, &format!("the seed of {} ended; stop its work", self.package));
            return Box::pin(async move { Err(error) });
        }
        self.services.create_user(self.package.clone(), self.run.clone(), args)
    }
}

/// The code of a put or a user call after the end of its seed.
const SEED_ENDED: &str = "seed_ended";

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

    /// The top-level paths that the package claims from its data, shared with the web shell (spec 8.5). The binary checks
    /// each one as it checks a declared path and keeps the accepted ones for the generation of `pool`. The default claims
    /// none.
    fn claimed_paths(&self, _pool: &PackagePool) -> Vec<SharedPath> {
        Vec::new()
    }

    /// The TypeScript members of this package's registries (ruling 13): a module augmentation of `ferrobase:server` that adds
    /// members to `interface Registries`, or `None`. A JS package that has this package as a peer gets the text in its
    /// declaration file. [`RustPackages::new`] checks the form and that each member is a registry of the decl.
    fn registry_types(&self) -> Option<&'static str> {
        None
    }

    /// Starts the services of an active package.
    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>>;

    /// The seed of the package (plan 4d). It runs whether the package is active or inactive, and starts no service of the
    /// package. A package whose decl has `has_seed` gives `Some`; `None` with `has_seed` is a failed run (`seed_missing`).
    fn seed(&self, _cx: SeedContext) -> Option<PackageFuture<'static, Result<(), PackageError>>> {
        None
    }

    /// The TLS names of the package (mail-1a, ruling 13): each is served by the TLS service while the package is active.
    /// The binary calls it for an active package with the settings that the context gets. The first name is the default
    /// name of the listeners of the package.
    fn tls_names(&self, _settings: &BTreeMap<String, Option<serde_json::Value>>) -> Vec<String> {
        Vec::new()
    }

    /// The functions that a client calls over the sync socket (plan 2d-1, ruling 10). The binary reads the list at the start of
    /// each installed package, active or not, and checks the names ([`crate::package_rpc::check_functions`]); only an active
    /// package gets its functions in the table. It takes no context, so `ferrobase types` can read it with no started package.
    fn functions(&self) -> Vec<RustFunction> {
        Vec::new()
    }

    /// The channels of the package (plan 2d-2, ruling 17). The binary reads the list at the start of each installed
    /// package, active or not, and checks it ([`crate::package_channels::check_channels`]); only an active package that
    /// started has its channels in the table, so a channel of another is `unknown_channel`.
    fn channels(&self) -> Vec<RustChannel> {
        Vec::new()
    }

    /// The after-append triggers of the `yjs` fields of the package (plan 2d-3, Task 17; spec 2d section 15.3). The binary
    /// reads the list at the start of each installed package, active or not, and checks it
    /// ([`crate::package_yjs::check_yjs_triggers`]); only an active package that started has its triggers. It takes no
    /// context: the handler gets one at each run.
    fn yjs_triggers(&self) -> Vec<RustYjsTrigger> {
        Vec::new()
    }

    /// The typed handles that this package gives to other packages (ruling 14), for [`PackagePool::handle`]. The binary
    /// calls it one time, after a successful `start`, with the context of that start; it removes the handles before the
    /// package stops. The default gives none.
    ///
    /// A call of a handle can still come after the stop of this package: another package can hold a stale `Arc`, or a
    /// call can be in flight at the stop. A giver must refuse or ignore work after its own stop.
    fn handles(&self, _cx: &Arc<PackageContext>) -> PackageHandles {
        PackageHandles::default()
    }

    /// The write guard of this package (plan dav-4, Task 3c; [`crate::package_guard`]): it checks a user's writes of the
    /// collections that it covers, where and after the JS guards run, and refuses them as a JS guard does. The binary
    /// calls it one time, after a successful `start`, with the context of that start, and takes the guard away before
    /// the package stops. The core calls the guard only for a collection that the package may address. The default
    /// gives none.
    fn guard(&self, _cx: &Arc<PackageContext>) -> Option<Arc<dyn crate::package_guard::RustGuard>> {
        None
    }

    /// The `before` offboard step of a user delete (plan offboard, ruling C3): it runs in the transaction of the delete,
    /// before the core rewrites the declared reassign fields, so it sees the rows as they were. The rules of
    /// [`RustPackage::offboard`] apply. The default does nothing.
    ///
    /// # Errors
    ///
    /// As [`RustPackage::offboard`].
    fn offboard_before(&self, _cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        Ok(OffboardCounts::new())
    }

    /// The main offboard step of a user delete (plan offboard, D3): it runs in the transaction of the delete, after the
    /// core reassign and before the users row changes, for an active package that started. The steps of all packages run
    /// in package-name order. It gives counts for the answer of the delete (at most 32 keys `^[a-z][a-zA-Z0-9_]{0,31}$`;
    /// core checks them). The default does nothing.
    ///
    /// The step runs on the writer thread. It must use only `cx` for data: each other handle (`PackageData`, `PackageDb`,
    /// `Database`, `PackageContext::system`) sends a command to the writer and waits for it, so the call waits for itself
    /// and the writer stops forever. It must cause no effect outside the transaction (a mail, a request, a file): a dry
    /// run and a failed delete roll the transaction back.
    ///
    /// # Errors
    ///
    /// [`OffboardError::Refused`] refuses the delete (`offboard_refused` with the code and the message);
    /// [`OffboardError::Failed`] fails it (`offboard_failed`; the cause goes to the log only). Each refused read or write
    /// of `cx` also fails the delete; a write over `writes.maxChangeBytes` fails it with `write_too_large` (413). Nothing
    /// of the delete commits.
    fn offboard(&self, _cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        Ok(OffboardCounts::new())
    }
}

/// The line that opens the module augmentation of a registry types text.
const TYPES_MODULE: &str = "declare module 'ferrobase:server' {";

/// The line that opens the registries in a registry types text.
const TYPES_INTERFACE: &str = "interface Registries {";

/// Checks the registry types `text` of `decl` (ruling 13): after optional lines of `//` comments it starts with
/// [`TYPES_MODULE`], it holds [`TYPES_INTERFACE`] with its closing `}` on a line of its own, and each member inside (a
/// trimmed line that starts with `'`) is named for a registry of `decl`. A member type must not have a line that is only
/// `}`: the scan takes such a line as the end of the interface. After the interface only blank lines, `//` lines and the
/// one closing `}` of the module are allowed, and that `}` is required.
fn check_registry_types(decl: &PackageDecl, text: &str) -> Result<(), ManifestError> {
    let refuse = |message: String| ManifestError {
        code: "manifest_registry_types",
        package: decl.name.to_string(),
        file: format!("rust:{}", decl.crate_name),
        field: "registryTypes".to_string(),
        message,
    };
    let mut lines = text.lines().skip_while(|line| line.trim_start().starts_with("//"));
    if lines.next().map(str::trim) != Some(TYPES_MODULE) {
        return Err(refuse(format!("the text must start with `{TYPES_MODULE}`, after lines of `//` comments")));
    }
    let mut lines = lines.map(str::trim).skip_while(|line| *line != TYPES_INTERFACE).skip(1);
    let mut closed = false;
    for line in lines.by_ref() {
        if line == "}" {
            closed = true;
            break;
        }
        let Some(member) = line.strip_prefix('\'') else { continue };
        let name = member.split_once('\'').map_or(member, |(name, _)| name);
        if !decl.registries.iter().any(|registry| registry.name == name) {
            return Err(refuse(format!("the member '{name}' is not a registry of the package {}", decl.name)));
        }
    }
    if !closed {
        return Err(refuse(format!("the text must hold `{TYPES_INTERFACE}` and its closing `}}`")));
    }
    let mut module_closed = false;
    for line in lines {
        let allowed = line.is_empty() || line.starts_with("//") || (line == "}" && !module_closed);
        if !allowed {
            return Err(refuse(format!(
                "after the interface only the closing `}}` of `{TYPES_MODULE}`, blank lines and `//` lines are allowed, not `{line}`"
            )));
        }
        module_closed |= line == "}";
    }
    if !module_closed {
        return Err(refuse(format!("the text must close `{TYPES_MODULE}` with a `}}` line")));
    }
    Ok(())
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
            if let Some(text) = package.registry_types() {
                check_registry_types(decl, text)?;
            }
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

impl PackageContext {
    /// The context with the Basic verify handle (plan dav-1a, ruling 19).
    #[must_use]
    pub fn with_auth(mut self, auth: PackageAuth) -> PackageContext {
        self.auth = Some(auth);
        self
    }

    /// The Basic verify handle; `None` in a context with no auth.
    #[must_use]
    pub fn auth(&self) -> Option<&PackageAuth> {
        self.auth.as_ref()
    }
}

/// The data handles of a context (plan dav-1b, ruling 22). Each is `None` when the binary gave no parts.
impl PackageContext {
    /// The context with the data parts of the binary.
    #[must_use]
    pub fn with_data(self, parts: DataParts) -> PackageContext {
        PackageContext { data: Some(parts), ..self }
    }

    /// A handle that reads and writes as `user`: the rules, the field rules, the guards and the hooks apply (ruling 2).
    /// A route that serves a signed-in caller uses [`PackageContext::as_caller`], not this handle, so that the scopes of
    /// the caller's token and the impersonation mark hold.
    #[must_use]
    pub fn as_user(&self, user: User) -> Option<PackageData> {
        let parts = self.data.clone()?;
        Some(PackageData::new(self.package.clone(), parts, self.entries.clone(), ferrobase_data::Authority::User(user), self.db.clone()))
    }

    /// A handle that reads and writes as the checked caller of a route ([`crate::package_auth::PackageAuth::verify_bearer`]):
    /// as [`PackageContext::as_user`] with the caller's user, and each write carries the caller's impersonation mark, so
    /// that the core writes its row of `_impersonation_commits` (spec 21). The handle of an API token with no `write`
    /// scope refuses each write with [`crate::package_data::DataError::Scope`] (`insufficient_scope`), as `ctx.db` of a
    /// JS route does. `None` when the context has no data parts, or when the mark does not fit the user (fail closed).
    #[must_use]
    pub fn as_caller(&self, caller: &BearerCaller) -> Option<PackageData> {
        let may_write = caller.scopes().is_none_or(|scopes| scopes.write);
        self.as_user(caller.user().clone())?.for_caller(caller.mark().cloned(), may_write, caller.scopes().is_some())
    }

    /// A handle with full authority: no rule and no guard runs; the hooks run (rulings 2, 4 and 10). Use it only where the
    /// package has its own access logic for the write, and put a comment at each call that says what is skipped and why it
    /// is safe.
    #[must_use]
    pub fn system(&self) -> Option<PackageData> {
        let parts = self.data.clone()?;
        Some(PackageData::new(self.package.clone(), parts, self.entries.clone(), ferrobase_data::Authority::Full, self.db.clone()))
    }

    /// The files service (spec 8.3); `None` also when the binary has no files service.
    #[must_use]
    pub fn files(&self) -> Option<PackageFiles> {
        let files = self.data.as_ref()?.files.clone()?;
        Some(PackageFiles(files))
    }

    /// The change-sequence handle (spec 8.4).
    #[must_use]
    pub fn changes(&self) -> Option<PackageChanges> {
        let parts = self.data.clone()?;
        Some(PackageChanges::new(self.package.clone(), parts, self.entries.clone()))
    }
}

/// The channels handle of a context (plan 2d-2, ruling 17).
impl PackageContext {
    /// The context with the publish handle of its channels.
    #[must_use]
    pub fn with_channels(self, channels: PackageChannels) -> PackageContext {
        PackageContext { channels: Some(channels), ..self }
    }

    /// The publish handle of the channels of the package; `None` when the binary gave none (a context of a test or of a
    /// tool with no hub).
    #[must_use]
    pub fn channels(&self) -> Option<&PackageChannels> {
        self.channels.as_ref()
    }
}

impl PackageContext {
    /// The same context with the seal handle of the package.
    #[must_use]
    pub fn with_seal(mut self, seal: PackageSeal) -> PackageContext {
        self.seal = Some(seal);
        self
    }

    /// The seal handle of the package (ruling 6), `None` when the binary gave none.
    #[must_use]
    pub fn seal(&self) -> Option<&PackageSeal> {
        self.seal.as_ref()
    }

    /// The same context with the keyed hash handle of the package.
    #[must_use]
    pub fn with_mac(mut self, mac: PackageMac) -> PackageContext {
        self.mac = Some(mac);
        self
    }

    /// The keyed hash handle of the package (ruling 6), `None` when the binary gave none.
    #[must_use]
    pub fn mac(&self) -> Option<&PackageMac> {
        self.mac.as_ref()
    }

    /// The same context with the users handle of the package.
    #[must_use]
    pub fn with_users(mut self, users: PackageUsers) -> PackageContext {
        self.users = Some(users);
        self
    }

    /// The users handle of the package (rulings 8, 9): a disable with a reason, and the list of the managers. `None` when
    /// the binary gave none.
    #[must_use]
    pub fn users(&self) -> Option<&PackageUsers> {
        self.users.as_ref()
    }

    /// The same context with the push handle of the package.
    #[must_use]
    pub fn with_push(mut self, push: PackagePush) -> PackageContext {
        self.push = Some(push);
        self
    }

    /// The push handle of the package (ruling 10): the one push service of the backend, in the budget of
    /// `push.sendsPerMinute` of server code. `None` when the binary gave none.
    #[must_use]
    pub fn push(&self) -> Option<&PackagePush> {
        self.push.as_ref()
    }

    /// The same context with the database that [`PackageContext::follow`] reads.
    #[must_use]
    pub fn with_follow(mut self, database: Arc<Database>) -> PackageContext {
        self.follow = Some(database);
        self
    }

    /// The changes of the package's collections and of `user_groups`, `group_members` and `users` after `after` (ruling
    /// 11; G203). `None` when the binary gave no database.
    #[must_use]
    pub fn follow(&self, after: u64) -> Option<Follow> {
        self.follow.as_ref().map(|database| Follow::new(database.clone(), &self.package, after))
    }

    /// The same context with the handle table of its start (ruling 14): [`PackageContext::pool`] reads the handles of the
    /// other packages from it.
    #[must_use]
    pub fn with_handles(mut self, table: HandleTable) -> PackageContext {
        self.handles = table;
        self
    }

    /// The clock of the database (ruling 13): the same time as its writer and its jobs.
    #[must_use]
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.db.clock()
    }
}

impl PackageContext {
    /// The same context with the convert service of the app (plan 2d-4, ruling 19).
    #[must_use]
    pub fn with_convert(mut self, convert: PackageConvert) -> PackageContext {
        self.convert = Some(convert);
        self
    }

    /// The convert service of the app; `None` in a context that the binary gave none.
    #[must_use]
    pub fn convert(&self) -> Option<&PackageConvert> {
        self.convert.as_ref()
    }

    /// The same context with the services of the `yjs` documents.
    #[must_use]
    pub fn with_yjs(mut self, services: YjsServices) -> PackageContext {
        self.yjs = Some(services);
        self
    }

    /// The documents of the `yjs` fields, with full authority: the fields of this package and, with a log line, of
    /// another package (ruling 66). With no service, each call is `unavailable_here`.
    #[must_use]
    pub fn yjs(&self) -> PackageYjs {
        PackageYjs { package: self.package.clone(), services: self.yjs.clone(), clock: self.db.clock(), run: None }
    }
}
