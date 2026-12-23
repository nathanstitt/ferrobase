//! The part of a dev build that the web build ([`super::DevWeb`]) and the native build
//! ([`crate::native::dev::DevNative`]) share: one dev engine with its three callbacks, the results that they collect,
//! the turn of the calls that run a task, the table of the registered clients, and the update of each client that a
//! task that ran no HMR stage gives.
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use rolldown::BundlerConfig;
use rolldown_common::{ClientHmrUpdate, Output};
use rolldown_dev::{BundleOutput, DevEngine, DevWatchOptions, RebuildStrategy};
use rolldown_error::{BatchedBuildDiagnostic, BuildDiagnostic, BuildResult};

use super::{ClientUpdate, FULL_BUILD, OBSERVER};
use crate::error::BuildError;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the callbacks of the engine gave during one task.
#[derive(Default)]
pub(crate) struct Pending {
    pub(crate) output: Option<BuildResult<BundleOutput>>,
    pub(crate) updates: Vec<ClientHmrUpdate>,
    pub(crate) hmr_error: Option<BatchedBuildDiagnostic>,
    /// The assets of the HMR stage, and their warnings.
    pub(crate) assets: Vec<Output>,
    pub(crate) asset_warnings: Vec<BuildDiagnostic>,
}

/// One dev engine and the state that each dev build keeps for it. The two builds reach its fields through `Deref`.
pub(crate) struct EngineCore {
    pub(crate) engine: DevEngine,
    pub(crate) pending: Arc<Mutex<Pending>>,
    /// Held by each call that runs a task and reads its results: the callbacks of the engine write into one `pending`,
    /// so one call must not take the results of the task of another.
    pub(crate) turn: tokio::sync::Mutex<()>,
    /// The registered clients, [`OBSERVER`] not among them, each with the ids that the build keeps for it. A client has
    /// an entry from `register_client` to `remove_client` (a page that goes; a reload is a new client).
    ///
    /// The web build keeps the proxy ids of the routes that a visit gave to the client (a chunk with no error). While a
    /// page holds such a route, a later failure of it never takes it out of the build: the error stays an error for the
    /// pages that hold it, and its fix reaches them as a patch. A visit of a client with no entry holds nothing, because
    /// nothing would ever remove the hold. The native build keeps no ids.
    pub(crate) clients: Mutex<BTreeMap<String, HashSet<String>>>,
    /// The count of the builds of the engine that ended: each call of its output callback.
    #[cfg(feature = "test-support")]
    pub(crate) builds: Arc<std::sync::atomic::AtomicUsize>,
    /// Set when the session dropped a `Create`, a `Delete` or a `package.json` change (plan nb-g40, R10): the engine
    /// never saw it, so its own rule (`should_clear_resolver_cache`) cannot clear the resolver cache for it.
    dropped: std::sync::atomic::AtomicBool,
}

impl EngineCore {
    /// The engine for `config`, with callbacks that collect each result into `pending`; its watcher is off and its
    /// output stays in memory. [`EngineCore::run`] starts it.
    pub(crate) fn new(config: BundlerConfig) -> Result<EngineCore, BuildError> {
        let pending = Arc::new(Mutex::new(Pending::default()));
        #[cfg(feature = "test-support")]
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let engine = DevEngine::new(
            config,
            rolldown_dev::DevOptions {
                on_hmr_updates: Some(Arc::new({
                    let pending = pending.clone();
                    move |result| match result {
                        Ok((updates, _files)) => lock(&pending).updates.extend(updates),
                        Err(error) => lock(&pending).hmr_error = Some(error),
                    }
                })),
                on_output: Some(Arc::new({
                    let pending = pending.clone();
                    #[cfg(feature = "test-support")]
                    let builds = builds.clone();
                    move |result| {
                        #[cfg(feature = "test-support")]
                        builds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let mut pending = lock(&pending);
                        // A task gives one output; an error is kept over a later output of the same task.
                        if !matches!(pending.output, Some(Err(_))) {
                            pending.output = Some(result);
                        }
                    }
                })),
                on_additional_assets: Some(Arc::new({
                    let pending = pending.clone();
                    move |output: BundleOutput| {
                        let mut pending = lock(&pending);
                        pending.assets.extend(output.assets);
                        pending.asset_warnings.extend(output.warnings);
                    }
                })),
                rebuild_strategy: Some(RebuildStrategy::Always),
                watch: Some(DevWatchOptions { enabled: Some(false), skip_write: true, ..Default::default() }),
                hot_update: None,
            },
        )
        .map_err(BuildError::Bundler)?;
        Ok(EngineCore {
            engine,
            pending,
            turn: tokio::sync::Mutex::default(),
            clients: Mutex::default(),
            #[cfg(feature = "test-support")]
            builds,
            dropped: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Records that the session dropped a change that could change a resolution: a `Create`, a `Delete`, or a change
    /// of a file named `package.json` (plan nb-g40, R10).
    pub(crate) fn note_dropped(&self) {
        self.dropped.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Clears the resolver cache when the session dropped such a change since the last task. rolldown_dev's
    /// `BundlingTask::should_clear_resolver_cache` clears it for a `Create`, a `Delete` or a `package.json` change that
    /// the task gets; a dropped one reaches no task, and the cache (which keeps misses and hits) would keep the old
    /// resolution: a new `widget.ts` next to a directory `widget/` would lose to the cached `widget/index.ts`, where the
    /// production build takes the file. Called before the task, under the turn.
    pub(crate) async fn clear_resolver_cache_if_dropped(&self) {
        if self.dropped.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.engine.bundler().lock().await.clear_resolver_cache();
        }
    }

    /// Registers [`OBSERVER`] and runs the first build. With no client, a task still says what a client would get (5d
    /// spec 10): the engine makes an update only for a registered client, and the observer is no page.
    pub(crate) async fn run(&self) -> Result<(), BuildError> {
        self.engine.register_client(OBSERVER.to_string()).await;
        self.engine.run().await.map_err(BuildError::Bundler)
    }

    /// Registers the client `client`: the HMR stage of each later task gives it one update. [`OBSERVER`] is always
    /// registered; a call with it does nothing.
    pub(crate) async fn register_client(&self, client: &str) {
        if client == OBSERVER {
            return;
        }
        self.engine.register_client(client.to_string()).await;
        lock(&self.clients).entry(client.to_string()).or_default();
    }

    /// Removes the client `client` and returns whether it was registered: it gets no more updates, and the engine drops
    /// its payloads that wait. [`OBSERVER`] is never removed; a call with it does nothing.
    pub(crate) async fn remove_client(&self, client: &str) -> bool {
        if client == OBSERVER {
            return false;
        }
        self.engine.remove_client(client).await;
        lock(&self.clients).remove(client).is_some()
    }

    /// The results of the callbacks of the last task, taken.
    pub(crate) fn take_pending(&self) -> Pending {
        std::mem::take(&mut *lock(&self.pending))
    }

    /// A task that built with no update of the observer ran no HMR stage: it was a full build (`full_build`, the full
    /// build after a delete, or a change that the engine ran as a full build after a failed one). No client can know
    /// what changed then, so each registered client with no update in `updates` gets a reload (5d review of Task 12).
    /// Returns whether the task was a full build.
    pub(crate) fn reload_after_full_build(&self, build_ok: bool, observer: &[ClientUpdate], updates: &mut Vec<ClientUpdate>) -> bool {
        let full_build = observer.is_empty() && build_ok;
        if full_build {
            let clients: Vec<String> =
                lock(&self.clients).keys().filter(|client| !updates.iter().any(|u| u.client() == client.as_str())).cloned().collect();
            updates.extend(clients.into_iter().map(|client| ClientUpdate::FullReload { client, reason: FULL_BUILD.to_string() }));
        }
        full_build
    }

    /// The observer's patches are reported as run, so that its record of the modules follows the output.
    pub(crate) async fn observer_ran(&self, observer: &[ClientUpdate]) {
        for update in observer {
            if let ClientUpdate::Patch { patch, .. } = update {
                self.engine.notify_payload_delivered(&patch.file).await;
            }
        }
    }
}
