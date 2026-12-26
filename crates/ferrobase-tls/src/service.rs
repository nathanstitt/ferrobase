//! The TLS service (ruling 16 to 21): it orders and renews the certificate of each managed name (ACME mode), or serves
//! one certificate from two files that it reads again (files mode). All time is the clock of the database.
//!
//! A stop (`TlsGuard::end`) ends only the waits: the wait for the clock, for the order mutex and for the ACME service. A
//! write of the store runs in `spawn_blocking` and is awaited to its end, so no write of the store happens after `end`
//! returns (ruling 21).
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use ferrobase_data::Clock;
use rustls::sign::CertifiedKey;
use rustls_pki_types::{DnsName, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::TlsError;
use crate::acme::{AcmeConfig, Challenges, NOT_BEFORE_ALLOWANCE_MS, issue};
use crate::acme_http::OwnedClient;
use crate::certified::{Certified, covers, key_from_pem, parse_chain_and_key, renew_at};
use crate::resolver::{CertResolver, normalise};
use crate::store::{CertRow, CertStore, NameRow};

/// The bytes of the two files of the files mode: the chain (PEM), then the key (PEM). Erased on drop.
pub type FilePair = (Zeroizing<Vec<u8>>, Zeroizing<Vec<u8>>);

/// The source of the two files of the files mode: the binary reads them with the checks of ruling 19. Gives the bytes of
/// the chain and of the key. It blocks: the service calls it in `spawn_blocking`.
pub type FileSource = Box<dyn Fn() -> Result<FilePair, TlsError> + Send + Sync>;

/// The mode of the service.
pub enum Mode {
    /// ACME (ruling 16).
    Acme {
        /// The settings of an order.
        config: AcmeConfig,
        /// The HTTP client of ACME.
        client: Arc<OwnedClient>,
        /// Where the certificates and the account are kept.
        store: Arc<dyn CertStore>,
    },
    /// Files (ruling 19).
    Files {
        /// Reads the two files.
        source: FileSource,
        /// Where the names that packages asked for are kept: the files mode reads them to tell that it does not serve
        /// them, and never writes (ruling 17).
        store: Arc<dyn CertStore>,
    },
}

/// What the service needs.
pub struct TlsConfig {
    /// `tls.domains`, in lower case, the first is the default.
    pub domains: Vec<String>,
    /// The mode.
    pub mode: Mode,
    /// The clock of the database.
    pub clock: Arc<dyn Clock>,
    /// The packages that are active at this start. A row of `_tls_names` of another package (removed or inactive) stays
    /// in the table, but its name is not served and gets no order.
    pub packages: Vec<String>,
    /// The most names that packages can ask for at run time: `serve` gives [`MAX_DYNAMIC_NAMES`]; another caller gives
    /// its own bound (plan 9-3, ruling 5).
    pub max_names: usize,
}

/// The first renewal back-off (ruling 16): 5 min; each next one is twice as long.
pub const BACKOFF_FIRST_MS: i64 = 5 * 60 * 1000;
/// The longest renewal back-off (ruling 16): 6 h.
pub const BACKOFF_MAX_MS: i64 = 6 * 60 * 60 * 1000;
/// The time between two reads of the files (ruling 19).
pub const FILES_CHECK_MS: i64 = 5 * 60 * 1000;
/// The most names that packages can ask for at run time in `serve` (ruling 15): each is one ACME order and one renewal
/// task. Another caller sets its own bound in [`TlsConfig::max_names`].
pub const MAX_DYNAMIC_NAMES: usize = 1000;

/// What each task shares: the clock, the resolver, the stop flag and the counts that the tests wait on.
struct Core {
    clock: Arc<dyn Clock>,
    resolver: CertResolver,
    stop: watch::Sender<bool>,
    /// False while the orders are held ([`Tls::start_held`]).
    allowed: watch::Sender<bool>,
    /// The count of waits that a renewal task entered (a renewal sleep, a back-off sleep, or the wait of a held order).
    waiting: watch::Sender<usize>,
    /// The count of failed orders.
    failures: watch::Sender<u64>,
    /// The count of checks of the files that are done.
    checks: watch::Sender<u64>,
}

impl Core {
    fn stopping(&self) -> bool {
        *self.stop.borrow()
    }

    /// Resolves when the service is told to stop.
    async fn stopped(&self) {
        let mut stop = self.stop.subscribe();
        // The sender lives in `self`, so the wait ends only at a stop.
        let _ = stop.wait_for(|stopped| *stopped).await;
    }

    /// `work`, or `None` when the stop comes first (the work is dropped).
    async fn until_stop<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.stopped() => None,
            value = work => Some(value),
        }
    }

    /// Waits until the clock is at `at_ms`; `false` when the stop comes first. The count of sleeps grows after the sleep
    /// exists and after the caller read the time that `at_ms` comes from, so a test that moves the clock after the count
    /// grew moves it after both.
    async fn sleep_until(&self, at_ms: i64) -> bool {
        let sleep = self.clock.sleep_until(at_ms);
        self.waiting.send_modify(|count| *count += 1);
        self.until_stop(sleep).await.is_some()
    }

    /// Waits until orders are allowed; `false` when the stop comes first. A wait counts as a sleep.
    async fn orders_allowed(&self) -> bool {
        let mut allowed = self.allowed.subscribe();
        if *allowed.borrow() {
            return true;
        }
        self.waiting.send_modify(|count| *count += 1);
        // The sender lives in `self`.
        self.until_stop(allowed.wait_for(|allowed| *allowed)).await.is_some()
    }
}

/// The names that packages asked for, and the order task of each name (ACME mode). The lock is never held across an
/// `await`.
#[derive(Default)]
struct Names {
    /// The owner package of each name that a package asked for. A name of `tls.domains` has none.
    owners: HashMap<String, String>,
    /// The order and renewal task of each managed name (ACME mode).
    orders: HashMap<String, JoinHandle<()>>,
}

/// What a change of the names needs. Each part is shared, so that a change runs in a task of its own.
#[derive(Clone)]
struct NameWork {
    core: Arc<Core>,
    /// What an order needs (ACME mode); `None` in the files mode.
    acme: Option<Arc<AcmeState>>,
    challenges: Challenges,
    /// The store behind its gate (both modes).
    store: Arc<GateStore>,
    names: Arc<Mutex<Names>>,
    /// [`TlsConfig::max_names`].
    max_names: usize,
}

/// The TLS service.
pub struct Tls {
    core: Arc<Core>,
    challenges: Challenges,
    reload: Arc<Notify>,
    /// The tasks that copy a new certificate of a name into the watch of a caller of `certificate`.
    forwarders: Mutex<Vec<JoinHandle<()>>>,
    work: NameWork,
    /// One `request_name` or `release_name` at a time, so that the check of a name and its change are one step.
    changes: Arc<tokio::sync::Mutex<()>>,
}

impl Tls {
    /// Starts the service. Files mode: the first read and checks happen here (a fault is the error of the start), and
    /// each row of `_tls_names` gives one warning `tls_name_not_served`. ACME mode: the stored rows are loaded and served
    /// (in `spawn_blocking`), each row of `_tls_names` of an active package (`TlsConfig::packages`) joins the names (a
    /// row of another package gives one warning `tls_name_not_served`), and one task orders and renews each name.
    ///
    /// # Errors
    /// Files: the error of the source or of the checks (`Chain`, `Key`, `KeyMismatch`, `NotNamed(domain)`, `Ended`,
    /// `NotYetValid`). Both modes: `Store`.
    pub async fn start(config: TlsConfig) -> Result<(Arc<Tls>, TlsGuard), TlsError> {
        Tls::start_with(config, true).await
    }

    /// As [`Tls::start`], but no certificate is ordered until [`Tls::allow_orders`]: for a caller that still releases
    /// names after the start. The stored certificates are served, and a name can be asked for and released.
    ///
    /// # Errors
    /// As [`Tls::start`].
    pub async fn start_held(config: TlsConfig) -> Result<(Arc<Tls>, TlsGuard), TlsError> {
        Tls::start_with(config, false).await
    }

    /// Ends the hold of [`Tls::start_held`]: each name that waits is ordered. With no hold it changes nothing.
    pub fn allow_orders(&self) {
        self.core.allowed.send_replace(true);
    }

    async fn start_with(config: TlsConfig, allowed: bool) -> Result<(Arc<Tls>, TlsGuard), TlsError> {
        let TlsConfig { domains, mode, clock, packages, max_names } = config;
        let mut names: Vec<String> = Vec::new();
        for domain in &domains {
            let name = normalise(domain);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let core = Arc::new(Core {
            clock,
            resolver: CertResolver::new(names.clone()),
            stop: watch::channel(false).0,
            allowed: watch::channel(allowed).0,
            waiting: watch::channel(0).0,
            failures: watch::channel(0).0,
            checks: watch::channel(0).0,
        });
        let challenges = Challenges::default();
        let reload = Arc::new(Notify::new());
        let mut state = Names::default();
        let (tasks, acme, gate) = match mode {
            Mode::Acme { config, client, store } => {
                // Each write goes through the gate, so `end` can wait for a write in flight and refuse the next ones.
                let gate = Arc::new(GateStore::new(store, core.resolver.clone()));
                let store: Arc<dyn CertStore> = gate.clone();
                let acme = Arc::new(AcmeState { config, client, store, order: tokio::sync::Mutex::new(()) });
                // A stored name joins the resolver and gets its order task (ruling 17). A name that `tls.domains` lists
                // now is the operator's: the row stays, but no package owns the name. A name of a package that is not
                // active is not served and gets no order: its row stays, so that the package gets it back at the next
                // start where it is active.
                let mut managed = names;
                for row in load_names(&gate).await? {
                    // Each row passed the check when it was written.
                    let Ok(name) = checked_name(&row.name) else { continue };
                    if !core.resolver.manages(&name) && !packages.contains(&row.package) {
                        tracing::warn!(
                            event = "tls_name_not_served",
                            name = row.name.as_str(),
                            package = row.package.as_str(),
                            "a TLS name of a package that is not active is not served"
                        );
                        continue;
                    }
                    if core.resolver.add(&name) {
                        state.owners.insert(name.clone(), row.package);
                        managed.push(name);
                    }
                }
                state.orders = start_acme(&core, &acme, &challenges, &managed).await?.into_iter().collect();
                (Vec::new(), Some(acme), gate)
            }
            Mode::Files { source, store } => {
                let gate = Arc::new(GateStore::new(store, core.resolver.clone()));
                // Read before the task of the files starts: a failed read then leaves no task behind.
                let stored = load_names(&gate).await?;
                let tasks = start_files(&core, source, &reload, names).await?;
                for row in stored {
                    tracing::warn!(
                        event = "tls_name_not_served",
                        name = row.name.as_str(),
                        package = row.package.as_str(),
                        "a TLS name that a package asked for is not served in the files mode"
                    );
                }
                (tasks, None, gate)
            }
        };
        let work = NameWork {
            core: Arc::clone(&core),
            acme,
            challenges: challenges.clone(),
            store: gate,
            names: Arc::new(Mutex::new(state)),
            max_names,
        };
        let tls =
            Arc::new(Tls { core, challenges, reload, forwarders: Mutex::default(), work, changes: Arc::new(tokio::sync::Mutex::new(())) });
        Ok((Arc::clone(&tls), TlsGuard { tls, tasks }))
    }

    /// Adds `name` for `package` (ruling 15, 16): ACME mode stores the row in `_tls_names`, serves the name and starts its
    /// order. Gives the watch of its certificate (`None` until the first one); it does not wait for the order. A name
    /// that is served already gives its watch and writes nothing.
    ///
    /// The change runs to its end in a task of its own, with the lock of the changes: a caller that drops this future does
    /// not cut the row from the name in memory (the write in `spawn_blocking` is not cancelled), and the next request or
    /// release waits for the change.
    ///
    /// # Errors
    /// `BadName`; `NamesFixed` in the files mode; `NotOwned` for a stored name of another package that the start did not
    /// serve (its own package gets it back with no second row); `TooManyNames` past `TlsConfig::max_names`; `Store`;
    /// `Stopped`.
    pub async fn request_name(&self, name: &str, package: &str) -> Result<watch::Receiver<Option<Certified>>, TlsError> {
        let name = checked_name(name)?;
        let change = Arc::clone(&self.changes).lock_owned().await;
        let (work, package) = (self.work.clone(), package.to_owned());
        let task = ferrobase_spawn::spawn(async move {
            let _change = change;
            work.request(name, package).await
        });
        // A task that panicked changed nothing that this caller can use.
        task.await.map_err(|_| TlsError::Store)?
    }

    /// Removes `name` of `package`: the order task, the name from the resolver, the stored certificate and the row. A
    /// name of `tls.domains` or of another package is `NotOwned`. The order task ends before the name leaves the
    /// resolver, so an order of the name that still runs cannot serve a validation certificate after this returns. As
    /// `request_name`, the change runs to its end in a task of its own.
    ///
    /// # Errors
    /// `BadName`; `NotOwned`; `Store` (the name is not served any more, and a second release ends the change).
    pub async fn release_name(&self, name: &str, package: &str) -> Result<(), TlsError> {
        let name = checked_name(name)?;
        let change = Arc::clone(&self.changes).lock_owned().await;
        let (work, package) = (self.work.clone(), package.to_owned());
        let task = ferrobase_spawn::spawn(async move {
            let _change = change;
            work.release(name, package).await
        });
        task.await.map_err(|_| TlsError::Store)?
    }

    /// The resolver of the listener.
    #[must_use]
    pub fn resolver(&self) -> CertResolver {
        self.core.resolver.clone()
    }

    /// The HTTP-01 answers (the router of `tls.httpPort`).
    #[must_use]
    pub fn challenges(&self) -> Challenges {
        self.challenges.clone()
    }

    /// The certificate of `name` for a listener of another part (ruling 18). Waits for the first certificate. The
    /// receiver gets each later certificate of the name.
    ///
    /// # Errors
    /// `NotManaged` for a name that `tls.domains` does not list; `Stopped` when the service ends first.
    pub async fn certificate(&self, name: &str) -> Result<watch::Receiver<Arc<CertifiedKey>>, TlsError> {
        let mut source = self.core.resolver.watch(name).ok_or(TlsError::NotManaged)?;
        let first = self.core.until_stop(first_certificate(&mut source)).await.flatten().ok_or(TlsError::Stopped)?;
        let (sender, receiver) = watch::channel(first);
        let forwarder = ferrobase_spawn::spawn(forward(Arc::clone(&self.core), source, sender));
        let mut forwarders = self.forwarders();
        forwarders.retain(|task| !task.is_finished());
        forwarders.push(forwarder);
        Ok(receiver)
    }

    /// Reads the files again now (SIGHUP; files mode). Does nothing in ACME mode.
    pub fn reload(&self) {
        self.reload.notify_one();
    }

    /// A watch of the count of sleeps that the renewal tasks entered, a renewal sleep and a back-off sleep alike (feature
    /// `test-support`). A test moves the clock after this count grew past the value that it expects, so the task has read
    /// the time that its sleep ends at.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn renewals_waiting(&self) -> watch::Receiver<usize> {
        self.core.waiting.subscribe()
    }

    /// A watch of the count of failed orders (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn failures(&self) -> watch::Receiver<u64> {
        self.core.failures.subscribe()
    }

    /// A watch of the count of checks of the files that are done (feature `test-support`). It grows after a check ends
    /// and after the time of the next check is set, so a test that waits on it sees the lines of the check.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn files_checks(&self) -> watch::Receiver<u64> {
        self.core.checks.subscribe()
    }

    fn forwarders(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.forwarders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn names(&self) -> std::sync::MutexGuard<'_, Names> {
        self.work.names()
    }
}

impl NameWork {
    fn names(&self) -> std::sync::MutexGuard<'_, Names> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The body of `request_name`; the caller holds the lock of the changes.
    async fn request(self, name: String, package: String) -> Result<watch::Receiver<Option<Certified>>, TlsError> {
        if self.core.stopping() {
            return Err(TlsError::Stopped);
        }
        if let Some(watch) = self.core.resolver.watch(&name) {
            return Ok(watch);
        }
        if self.acme.is_none() {
            return Err(TlsError::NamesFixed);
        }
        // A stored row that the start did not serve (its package was not active then) belongs to its package: that
        // package gets the name back with no second row, and another package cannot take it.
        let store = Arc::clone(&self.store);
        let key = name.clone();
        let stored = ferrobase_spawn::spawn_blocking(move || store.name_row(&key)).await.map_err(|_| TlsError::Store)??;
        match stored {
            Some(stored) if stored.package != package => return Err(TlsError::NotOwned),
            Some(_) => {}
            None => {
                if self.names().owners.len() >= self.max_names {
                    return Err(TlsError::TooManyNames);
                }
                let row = NameRow { name: name.clone(), package: package.clone(), added_at_ms: self.core.clock.now_ms() };
                let store = Arc::clone(&self.store);
                ferrobase_spawn::spawn_blocking(move || store.add_name(&row)).await.map_err(|_| TlsError::Store)??;
            }
        }
        self.core.resolver.add(&name);
        let watch = self.core.resolver.watch(&name).ok_or(TlsError::NotManaged)?;
        let mut names = self.names();
        if let Some(acme) = &self.acme {
            names.orders.insert(name.clone(), order_task(&self.core, acme, &self.challenges, &name, None));
        }
        names.owners.insert(name.clone(), package.clone());
        drop(names);
        tracing::info!(event = "tls_name_added", name = name.as_str(), package = package.as_str());
        Ok(watch)
    }

    /// The body of `release_name`; the caller holds the lock of the changes. The owner is forgotten last, so a release
    /// that fails on the store can be done again.
    async fn release(self, name: String, package: String) -> Result<(), TlsError> {
        if self.names().owners.get(&name) != Some(&package) {
            return Err(TlsError::NotOwned);
        }
        let order = self.names().orders.remove(&name);
        if let Some(order) = order {
            order.abort();
            // An aborted task gives `Cancelled`; the drop of its future withdraws its challenge.
            let _ = order.await;
        }
        self.core.resolver.remove(&name);
        let store = Arc::clone(&self.store);
        let key = name.clone();
        // The name is not managed now: `remove_cert` waits for a save of the aborted order that is in flight, and the gate
        // refuses each later save of the name.
        ferrobase_spawn::spawn_blocking(move || store.remove_cert(&key).and_then(|()| store.remove_name(&key)))
            .await
            .map_err(|_| TlsError::Store)??;
        self.names().owners.remove(&name);
        tracing::info!(event = "tls_name_released", name = name.as_str(), package = package.as_str());
        Ok(())
    }
}

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tls").finish_non_exhaustive()
    }
}

/// Ends the tasks of the service (ruling 21). Dropped: the tasks are aborted.
pub struct TlsGuard {
    tls: Arc<Tls>,
    /// The task of the files mode. The order tasks are in the map of the service.
    tasks: Vec<JoinHandle<()>>,
}

impl TlsGuard {
    /// Stops the tasks and waits for them. A wait for the clock, for the order mutex or for the ACME service ends at
    /// once (an order in progress is dropped, and its challenge is withdrawn). Then the store is closed: a write in
    /// flight (the dropped order may have one) ends before this returns, and each later write is refused.
    pub async fn end(mut self) {
        self.tls.core.stop.send_replace(true);
        for task in std::mem::take(&mut self.tasks) {
            // A task that panicked has nothing more to join.
            let _ = task.await;
        }
        let orders = std::mem::take(&mut self.tls.names().orders);
        for task in orders.into_values() {
            let _ = task.await;
        }
        let forwarders = std::mem::take(&mut *self.tls.forwarders());
        for task in forwarders {
            let _ = task.await;
        }
        let gate = Arc::clone(&self.tls.work.store);
        // The write lock waits for a write that holds the read lock; a panic of the closing thread leaves nothing to do.
        let _ = ferrobase_spawn::spawn_blocking(move || gate.close()).await;
    }
}

impl Drop for TlsGuard {
    fn drop(&mut self) {
        self.tls.core.stop.send_replace(true);
        // The unclean path: a write in flight is not waited for, and each write that starts after this call is refused.
        self.tls.work.store.try_close();
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tls.names().orders.values() {
            task.abort();
        }
        for task in self.tls.forwarders().iter() {
            task.abort();
        }
    }
}

impl std::fmt::Debug for TlsGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsGuard").finish_non_exhaustive()
    }
}

/// The first certificate of a name; `None` when the watch ends.
async fn first_certificate(source: &mut watch::Receiver<Option<Certified>>) -> Option<Arc<CertifiedKey>> {
    let seen = source.wait_for(Option::is_some).await.ok()?;
    seen.as_ref().map(|certified| Arc::clone(&certified.key))
}

/// Copies each certificate of `source` into `sender` until the service stops or no receiver is left.
async fn forward(core: Arc<Core>, mut source: watch::Receiver<Option<Certified>>, sender: watch::Sender<Arc<CertifiedKey>>) {
    loop {
        // A certificate that came between the first read and now is copied first. The same certificate is not sent again:
        // a receiver would see a change that is none.
        if let Some(certified) = source.borrow_and_update().as_ref() {
            sender.send_if_modified(|current| {
                let changed = !Arc::ptr_eq(current, &certified.key);
                if changed {
                    *current = Arc::clone(&certified.key);
                }
                changed
            });
        }
        tokio::select! {
            biased;
            () = core.stopped() => return,
            () = sender.closed() => return,
            changed = source.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

// ---- ACME mode ----

/// The store of the tasks: each write takes the read lock of the gate for its whole length and is refused once the gate
/// is closed. `TlsGuard::end` closes it with the write lock, so it waits for each write in flight (also one of an order
/// that a stop dropped: its `spawn_blocking` is not cancelled) and no write follows.
///
/// A certificate is saved only for a name that the resolver manages, under the read lock; `remove_cert` takes the write
/// lock. So after a release takes the name out of the resolver, its `remove_cert` waits for a save in flight (an order
/// that the release aborted does not cancel its `spawn_blocking`), and no later save of the name lands.
struct GateStore {
    inner: Arc<dyn CertStore>,
    resolver: CertResolver,
    closed: RwLock<bool>,
    /// Set by `try_close`, which must not wait for the lock: a write that starts later sees it under its read lock.
    shut: AtomicBool,
}

impl GateStore {
    fn new(inner: Arc<dyn CertStore>, resolver: CertResolver) -> GateStore {
        GateStore { inner, resolver, closed: RwLock::new(false), shut: AtomicBool::new(false) }
    }

    /// Closes the gate; waits for each write in flight.
    fn close(&self) {
        *self.closed.write().unwrap_or_else(PoisonError::into_inner) = true;
    }

    /// Closes the gate without a wait: a write in flight goes on, and each write that starts after this call is refused.
    /// The flag is not behind the lock, so a write in flight (it holds the read lock) does not stop this call.
    fn try_close(&self) {
        self.shut.store(true, Ordering::SeqCst);
    }

    fn write<T>(&self, write: impl FnOnce(&dyn CertStore) -> Result<T, TlsError>) -> Result<T, TlsError> {
        let closed = self.closed.read().unwrap_or_else(PoisonError::into_inner);
        if *closed || self.shut.load(Ordering::SeqCst) {
            return Err(TlsError::Store);
        }
        write(self.inner.as_ref())
    }
}

impl CertStore for GateStore {
    fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError> {
        self.inner.load()
    }

    fn save(&self, row: &CertRow) -> Result<(), TlsError> {
        self.write(|store| if self.resolver.manages(&row.name) { store.save(row) } else { Err(TlsError::Store) })
    }

    fn account(&self, directory: &str) -> Result<Option<Zeroizing<String>>, TlsError> {
        self.inner.account(directory)
    }

    fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError> {
        self.write(|store| store.save_account(directory, credentials))
    }

    fn names(&self) -> Result<Vec<NameRow>, TlsError> {
        self.inner.names()
    }

    fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError> {
        self.inner.name_row(name)
    }

    fn add_name(&self, row: &NameRow) -> Result<(), TlsError> {
        self.write(|store| store.add_name(row))
    }

    fn remove_name(&self, name: &str) -> Result<(), TlsError> {
        self.write(|store| store.remove_name(name))
    }

    fn remove_cert(&self, name: &str) -> Result<(), TlsError> {
        // The write lock: a save in flight ends first (see the type).
        let closed = self.closed.write().unwrap_or_else(PoisonError::into_inner);
        if *closed || self.shut.load(Ordering::SeqCst) {
            return Err(TlsError::Store);
        }
        self.inner.remove_cert(name)
    }
}

/// What the order tasks share.
struct AcmeState {
    config: AcmeConfig,
    client: Arc<OwnedClient>,
    store: Arc<dyn CertStore>,
    /// One order at a time in a process (ruling 17).
    order: tokio::sync::Mutex<()>,
}

/// Loads the stored rows, serves the ones that are usable, and starts the task of each name in the order of `names`.
async fn start_acme(
    core: &Arc<Core>,
    acme: &Arc<AcmeState>,
    challenges: &Challenges,
    names: &[String],
) -> Result<Vec<(String, JoinHandle<()>)>, TlsError> {
    let store = Arc::clone(&acme.store);
    let (rows, _unopened) = ferrobase_spawn::spawn_blocking(move || store.load()).await.map_err(|_| TlsError::Store)??;
    let now = core.clock.now_ms();
    let mut tasks = Vec::with_capacity(names.len());
    for name in names {
        // A row that another directory issued (a change of `tls.acme.directory`) is never served: its issuer is not the
        // one the operator trusts now, so the name is ordered again.
        let current = rows
            .iter()
            .find(|row| normalise(&row.name) == *name && row.directory == acme.config.directory)
            .and_then(|row| serve_stored(core, name, row, now));
        tasks.push((name.clone(), order_task(core, acme, challenges, name, current)));
    }
    Ok(tasks)
}

/// The rows of `_tls_names` (in `spawn_blocking`).
async fn load_names(store: &Arc<GateStore>) -> Result<Vec<NameRow>, TlsError> {
    let store = Arc::clone(store);
    ferrobase_spawn::spawn_blocking(move || store.names()).await.map_err(|_| TlsError::Store)?
}

/// The name that `request_name` and `release_name` use: normalised, and a DNS name (ruling 15).
fn checked_name(name: &str) -> Result<String, TlsError> {
    let name = normalise(name);
    // `normalise` takes one trailing dot away: a name with a second one is not the name without them.
    if name.ends_with('.') {
        return Err(TlsError::BadName);
    }
    // 1 to 253 bytes; labels of 1 to 63 letters, digits, `-` and `_`; a last label that is not a number. So no IP address
    // (an IPv4 address has a number as its last label; IPv6 and `[…]` have bytes that a DNS name has not) and no wildcard.
    DnsName::try_from(name.as_str()).map_err(|_| TlsError::BadName)?;
    Ok(name)
}

/// Starts the order and renewal task of `name`.
fn order_task(core: &Arc<Core>, acme: &Arc<AcmeState>, challenges: &Challenges, name: &str, current: Option<(i64, i64)>) -> JoinHandle<()> {
    let renewal = Renewal { core: Arc::clone(core), acme: Arc::clone(acme), challenges: challenges.clone(), name: name.to_owned() };
    ferrobase_spawn::spawn(renewal.run(current))
}

/// Serves a stored row when it is usable now: it parses, its key matches, its leaf names `name`, and it is inside its
/// validity (an ended or a not yet valid certificate is never served). Gives its validity.
fn serve_stored(core: &Core, name: &str, row: &CertRow, now: i64) -> Option<(i64, i64)> {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(row.key_der.to_vec()));
    let certified = parse_chain_and_key(row.chain_pem.as_bytes(), key).ok()?;
    let leaf = certified.key.cert.first()?;
    // The same allowance for a start in the future as a fresh order has (`check_chain`), so a restart does not order again.
    let started = certified.not_before_ms <= now.saturating_add(NOT_BEFORE_ALLOWANCE_MS);
    let usable = covers(leaf, name).ok()? && started && now < certified.not_after_ms;
    if !usable {
        tracing::info!(event = "tls_stored_certificate_unused");
        return None;
    }
    let validity = (certified.not_before_ms, certified.not_after_ms);
    core.resolver.set(name, certified);
    Some(validity)
}

/// The task of one name.
struct Renewal {
    core: Arc<Core>,
    acme: Arc<AcmeState>,
    challenges: Challenges,
    name: String,
}

impl Renewal {
    /// Orders the certificate at once (no `current`) or at its renewal time, and again at each renewal time; a failed
    /// order keeps the certificate that is served and is tried again after the back-off.
    async fn run(self, mut current: Option<(i64, i64)>) {
        let mut backoff = BACKOFF_FIRST_MS;
        // A certificate that is born past its renewal time must not make a loop of orders.
        let mut earliest = i64::MIN;
        loop {
            let now = self.core.clock.now_ms();
            let due = current.map_or(now, |(not_before, not_after)| renew_at(not_before, not_after)).max(earliest);
            if due > now && !self.core.sleep_until(due).await {
                return;
            }
            if !self.core.orders_allowed().await {
                return;
            }
            let Some(turn) = self.core.until_stop(self.acme.order.lock()).await else {
                return;
            };
            let Some(issued) = self.core.until_stop(self.order()).await else {
                return;
            };
            let outcome = match issued {
                Ok(row) => self.keep(row).await,
                Err(error) => Err(error),
            };
            drop(turn);
            match outcome {
                Ok(validity) => {
                    current = Some(validity);
                    backoff = BACKOFF_FIRST_MS;
                    earliest = self.core.clock.now_ms().saturating_add(BACKOFF_FIRST_MS);
                }
                Err(error) => {
                    tracing::error!(
                        event = "tls_renewal_failed",
                        code = error.code(),
                        "a TLS certificate was not renewed; the old one stays"
                    );
                    self.core.failures.send_modify(|count| *count += 1);
                    let retry = self.core.clock.now_ms().saturating_add(backoff);
                    backoff = backoff.saturating_mul(2).min(BACKOFF_MAX_MS);
                    if !self.core.sleep_until(retry).await {
                        return;
                    }
                }
            }
        }
    }

    async fn order(&self) -> Result<CertRow, TlsError> {
        issue(&self.name, &self.acme.config, &self.acme.client, &self.acme.store, &self.core.resolver, &self.challenges, &self.core.clock)
            .await
    }

    /// Stores the new row, then serves it. A store that fails is a failed try: the new certificate is not served, so that
    /// a restart serves what is stored. The write is awaited to its end (a stop does not cut it).
    async fn keep(&self, row: CertRow) -> Result<(i64, i64), TlsError> {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(row.key_der.to_vec()));
        let certified = parse_chain_and_key(row.chain_pem.as_bytes(), key).map_err(|_| TlsError::BadChain)?;
        let validity = (certified.not_before_ms, certified.not_after_ms);
        let store = Arc::clone(&self.acme.store);
        ferrobase_spawn::spawn_blocking(move || store.save(&row)).await.map_err(|_| TlsError::Store)??;
        self.core.resolver.set(&self.name, certified);
        // The renewal time is in the line so that an operator need not compute it (the staging checklist of the README).
        tracing::info!(
            event = "tls_renewed",
            name = self.name.as_str(),
            not_after_ms = validity.1,
            renew_at_ms = renew_at(validity.0, validity.1)
        );
        Ok(validity)
    }
}

// ---- files mode ----

/// What the files task keeps between two checks.
struct FileState {
    /// The bytes of the certificate in use.
    kept: FilePair,
    /// Its validity.
    validity: (i64, i64),
    /// True once `tls_files_cert_ends_soon` was a warning for this certificate (one warning each certificate).
    warned: bool,
    /// True once `tls_files_cert_ended` was told for this certificate.
    ended_told: bool,
    /// The fault of the last check, to tell a fault once and not at each check.
    fault: Option<Fault>,
}

struct Fault {
    code: &'static str,
    /// The bytes that failed (none for a source that failed).
    pair: Option<FilePair>,
}

fn same_pair(a: &FilePair, b: &FilePair) -> bool {
    // Two buffers that this process holds: a plain compare is enough.
    *a.0 == *b.0 && *a.1 == *b.1
}

/// Reads the two files in `spawn_blocking` (the source reads files).
async fn read(source: &Arc<FileSource>) -> Result<FilePair, TlsError> {
    let source = Arc::clone(source);
    ferrobase_spawn::spawn_blocking(move || (*source)()).await.map_err(|_| TlsError::File("the file source failed".to_owned()))?
}

/// The checks of ruling 19 on bytes that were read: the chain and the key parse and match, the leaf names each domain,
/// and the certificate is inside its validity now.
fn verify(pair: &FilePair, domains: &[String], now: i64) -> Result<Certified, TlsError> {
    let key = key_from_pem(&pair.1)?;
    let certified = parse_chain_and_key(&pair.0, key)?;
    let leaf = certified.key.cert.first().ok_or(TlsError::Chain)?;
    for domain in domains {
        if !covers(leaf, domain)? {
            return Err(TlsError::NotNamed(domain.clone()));
        }
    }
    if certified.not_after_ms <= now {
        return Err(TlsError::Ended);
    }
    if certified.not_before_ms > now {
        return Err(TlsError::NotYetValid);
    }
    Ok(certified)
}

/// The first read and checks (a fault is the error of the start), then the task of the checks.
async fn start_files(
    core: &Arc<Core>,
    source: FileSource,
    reload: &Arc<Notify>,
    domains: Vec<String>,
) -> Result<Vec<JoinHandle<()>>, TlsError> {
    let source = Arc::new(source);
    let pair = read(&source).await?;
    let certified = verify(&pair, &domains, core.clock.now_ms())?;
    let mut state = FileState {
        validity: (certified.not_before_ms, certified.not_after_ms),
        kept: pair,
        warned: false,
        ended_told: false,
        fault: None,
    };
    core.resolver.set_all(certified);
    warn_near_the_end(&mut state, core.clock.now_ms());
    // The time of the first check is fixed here, before the task runs, so a clock that moves after `start` still reaches it.
    let due = core.clock.now_ms().saturating_add(FILES_CHECK_MS);
    Ok(vec![ferrobase_spawn::spawn(watch_files(Arc::clone(core), source, Arc::clone(reload), domains, state, due))])
}

/// Reads the files again at each `FILES_CHECK_MS` of the clock and at each `reload`.
async fn watch_files(
    core: Arc<Core>,
    source: Arc<FileSource>,
    reload: Arc<Notify>,
    domains: Vec<String>,
    mut state: FileState,
    mut due: i64,
) {
    loop {
        let sleep = core.clock.sleep_until(due);
        tokio::select! {
            biased;
            () = core.stopped() => return,
            () = reload.notified() => {}
            () = sleep => {}
        }
        check_files(&core, &source, &domains, &mut state).await;
        if core.stopping() {
            return;
        }
        due = core.clock.now_ms().saturating_add(FILES_CHECK_MS);
        core.checks.send_modify(|count| *count += 1);
    }
}

/// One check: new bytes that pass are served; a fault keeps the old certificate.
async fn check_files(core: &Core, source: &Arc<FileSource>, domains: &[String], state: &mut FileState) {
    let read = read(source).await;
    let now = core.clock.now_ms();
    match read {
        Ok(pair) if same_pair(&pair, &state.kept) => state.fault = None,
        Ok(pair) => match verify(&pair, domains, now) {
            Ok(certified) => {
                state.validity = (certified.not_before_ms, certified.not_after_ms);
                state.kept = pair;
                state.warned = false;
                state.ended_told = false;
                state.fault = None;
                core.resolver.set_all(certified);
                tracing::info!(event = "tls_files_reloaded");
            }
            Err(error) => tell_fault(state, &error, Some(pair)),
        },
        Err(error) => tell_fault(state, &error, None),
    }
    warn_near_the_end(state, now);
}

/// Writes the error line of a fault, once for the same fault (a check of every 5 minutes that failed the same way would
/// send an event to Sentry each time). The old certificate stays.
fn tell_fault(state: &mut FileState, error: &TlsError, pair: Option<FilePair>) {
    let code = error.code();
    let repeated = state.fault.as_ref().is_some_and(|fault| {
        fault.code == code
            && match (&fault.pair, &pair) {
                (Some(old), Some(new)) => same_pair(old, new),
                (None, None) => true,
                _ => false,
            }
    });
    if !repeated {
        tracing::error!(event = "tls_files_reload_failed", code, "the TLS files were not reloaded; the old certificate stays");
    }
    state.fault = Some(Fault { code, pair });
}

/// A certificate with a third of its life left or less: one warning for each certificate in use (a warning is a Sentry
/// event), an info line at the later checks.
fn warn_near_the_end(state: &mut FileState, now: i64) {
    // The bytes may be unchanged while the clock passes the end: each check looks at the validity again. One error for a
    // certificate (an error is a Sentry event); clients see the end, as for ACME (ruling 16).
    if now >= state.validity.1 {
        if !state.ended_told {
            state.ended_told = true;
            tracing::error!(event = "tls_files_cert_ended", "the served TLS certificate file has ended");
        }
        return;
    }
    if now < renew_at(state.validity.0, state.validity.1) {
        return;
    }
    if state.warned {
        tracing::info!(event = "tls_files_cert_ends_soon");
    } else {
        state.warned = true;
        tracing::warn!(event = "tls_files_cert_ends_soon", "a TLS certificate file ends soon");
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    /// A gate over `memory` for the managed name `a.example`.
    fn gate_of(memory: Arc<MemoryStore>) -> GateStore {
        GateStore::new(memory, CertResolver::new(vec!["a.example".to_owned()]))
    }

    fn cert_row(name: &str) -> CertRow {
        CertRow {
            name: name.to_owned(),
            directory: String::new(),
            chain_pem: String::new(),
            key_der: Zeroizing::new(Vec::new()),
            not_after_ms: 0,
        }
    }

    /// A certificate of a name that the resolver does not manage (a released name) is not saved.
    #[test]
    fn a_certificate_of_a_name_that_is_not_managed_is_not_saved() {
        let memory = Arc::new(MemoryStore::default());
        let gate = gate_of(memory.clone());
        assert_eq!(gate.save(&cert_row("b.example")), Err(TlsError::Store));
        assert_eq!(memory.saves(), 0);
        // The twin: a managed name is saved.
        assert_eq!(gate.save(&cert_row("a.example")), Ok(()));
        assert_eq!(memory.saves(), 1);
    }

    #[test]
    fn a_closed_gate_refuses_each_write_and_an_open_gate_passes_it() {
        let memory = Arc::new(MemoryStore::default());
        let gate = gate_of(memory.clone());
        assert_eq!(gate.save_account("directory", "credentials"), Ok(()));
        gate.close();
        assert_eq!(gate.save_account("directory", "other"), Err(TlsError::Store));
        assert_eq!(gate.save(&cert_row("a.example")), Err(TlsError::Store));
        assert_eq!(gate.remove_cert("a.example"), Err(TlsError::Store));
        assert_eq!(memory.accounts(), 1);
        assert_eq!(memory.saves(), 0);
        // A read still works.
        assert!(gate.load().is_ok());
    }

    #[test]
    fn try_close_closes_a_gate_with_no_write_in_flight() {
        let gate = gate_of(Arc::new(MemoryStore::default()));
        gate.try_close();
        assert_eq!(gate.save_account("directory", "credentials"), Err(TlsError::Store));
    }

    /// The unclean stop (the drop of the guard) while a write is in flight: the write is not waited for, but no later
    /// write starts, also not after the write in flight ends.
    #[test]
    fn try_close_with_a_write_in_flight_refuses_each_later_write() {
        let memory = Arc::new(MemoryStore::default());
        let gate = gate_of(memory.clone());
        let in_flight = gate.closed.read().unwrap();
        gate.try_close();
        drop(in_flight);
        assert_eq!(gate.save_account("directory", "credentials"), Err(TlsError::Store));
        assert_eq!(memory.accounts(), 0);
    }
}
