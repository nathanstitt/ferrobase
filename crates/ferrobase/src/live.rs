//! The live generation of `serve` (plan 4c, ruling 16): one value that holds the current pool, the routes of the Rust
//! packages, the inputs, the schema version and the facts of the set that a reload compares, which each request reads
//! once. A package operation replaces it in the swap under the hold of the writer; a `SIGHUP` reload replaces it with
//! the same pool after the swap of the code.
//!
//! No `static` holds any of it: `Live` is a value of the start of `serve` (the owner rule of 2026-12-15).
use std::{
    collections::BTreeMap,
    sync::{Arc, PoisonError, RwLock, Weak},
};

use ferrobase_data::{Busy, Commit, HookSession, Op, PackageRow, Row, ServerCode, User, WriteError, grants::Grants};
use ferrobase_js::{Bundle, Pool};

use crate::backend::{BackendInputs, Ledger};
use crate::help_values::{HelpSource, HelpValues};
use crate::reload::DeclaredKeys;
use crate::rust_runtime::{PackageState, RustRoutes};

/// A new random id of a start of `serve` (plan 9-0, Task 4): the first part of the id of each pool of the start, so that
/// two starts in one process do not give two pools one id. It is a value of the start, not of the process.
///
/// # Errors
///
/// The random source of the system failed.
pub(crate) fn start_id() -> anyhow::Result<u64> {
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(|error| anyhow::anyhow!("cannot make the random id of the start: {error}"))?;
    Ok(u64::from_le_bytes(random))
}

/// One generation of `serve` (ruling 16).
pub(crate) struct Generation {
    /// The pool of the server code.
    pub pool: Arc<Pool>,
    /// The inputs of the set (the app, the bundle, the migrations, the templates, the settings of the packages).
    pub inputs: Arc<BackendInputs>,
    /// The routes of the Rust packages.
    pub rust_routes: RustRoutes,
    /// The state of each installed Rust package.
    pub states: Vec<PackageState>,
    /// The schema version that the hub gives its clients.
    pub schema_version: String,
    /// The build id of the web files and the server bundle.
    pub build_id: String,
    /// The client build id of the web files (ruling 21): the hub compares it with the `build` of a web `hello`.
    pub client_build_id: String,
    /// The migration ledger after the last change: a reload computes the schema version of its build with it.
    pub ledger: Ledger,
    /// The name and the version of each package of the set: a reload refuses another one.
    pub base_set: Vec<(String, String)>,
    /// The declared settings and secrets of each package: a reload refuses other ones.
    pub setting_keys: Vec<(String, DeclaredKeys)>,
    /// The rows of `_packages` of origin `operator`: a reload loads the same operator packages (ruling 50).
    pub operator: Vec<PackageRow>,
    /// The number of the generation: 0 at the start, one more at each operation and each reload.
    pub number: u64,
    /// True for the generation of a `SIGHUP` reload: the code serves from a newer build than `inputs`, so a seed run, which
    /// seeds with `inputs`, waits for a restart (ruling 43 of 4d).
    pub reloaded: bool,
    /// The generation of the writer that this generation serves (`Database::write_generation`): a sync write that the hub
    /// decided with the pool of this generation carries it, and the writer refuses it after another operation (I1 of the
    /// review of Task 12). A reload keeps it: it changes no schema.
    pub write_stamp: u64,
    /// The runtime of the start: the drop of the last holder of the pool sends its retire there.
    pub handle: tokio::runtime::Handle,
    /// The values of `GET /api/packages/help-values` (plan 4e, ruling 28) for the packages and the settings of `inputs`: an
    /// operation computes them again for its set, and a reload for the help files of its build (the settings stay); a
    /// grant change keeps them.
    pub help_values: Arc<HelpValues>,
}

impl Generation {
    /// The same generation with the code of a `SIGHUP` reload: the same pool (its swap changed its code), the build ids of
    /// the reload, and the next number.
    pub(crate) fn reloaded(&self, build_id: String, client_build_id: String) -> Generation {
        Generation {
            pool: self.pool.clone(),
            inputs: self.inputs.clone(),
            rust_routes: self.rust_routes.clone(),
            states: self.states.clone(),
            schema_version: self.schema_version.clone(),
            build_id,
            client_build_id,
            ledger: self.ledger.clone(),
            base_set: self.base_set.clone(),
            setting_keys: self.setting_keys.clone(),
            operator: self.operator.clone(),
            number: self.number + 1,
            reloaded: true,
            write_stamp: self.write_stamp,
            handle: self.handle.clone(),
            help_values: self.help_values.clone(),
        }
    }
}

impl Generation {
    /// The same generation with the inputs and the operator rows of a grant change, and the next number. The pool, the
    /// routes and the build ids stay.
    fn with_grants(&self, inputs: Arc<BackendInputs>, operator: Vec<PackageRow>) -> Generation {
        Generation {
            pool: self.pool.clone(),
            inputs,
            rust_routes: self.rust_routes.clone(),
            states: self.states.clone(),
            schema_version: self.schema_version.clone(),
            build_id: self.build_id.clone(),
            client_build_id: self.client_build_id.clone(),
            ledger: self.ledger.clone(),
            base_set: self.base_set.clone(),
            setting_keys: self.setting_keys.clone(),
            operator,
            number: self.number + 1,
            reloaded: self.reloaded,
            // A grant change installs no schema, so the writer keeps its generation.
            write_stamp: self.write_stamp,
            handle: self.handle.clone(),
            help_values: self.help_values.clone(),
        }
    }

    /// The same generation, with the same number, that serves the writer generation `write_stamp`: the start installs it when
    /// the database is open, before the Rust packages start, so that a write of a data handle in a package's `start` names
    /// the generation of the writer and not the placeholder of the first generation.
    pub(crate) fn with_write_stamp(&self, write_stamp: u64) -> Generation {
        Generation {
            pool: self.pool.clone(),
            inputs: self.inputs.clone(),
            rust_routes: self.rust_routes.clone(),
            states: self.states.clone(),
            schema_version: self.schema_version.clone(),
            build_id: self.build_id.clone(),
            client_build_id: self.client_build_id.clone(),
            ledger: self.ledger.clone(),
            base_set: self.base_set.clone(),
            setting_keys: self.setting_keys.clone(),
            operator: self.operator.clone(),
            number: self.number,
            reloaded: self.reloaded,
            write_stamp,
            handle: self.handle.clone(),
            help_values: self.help_values.clone(),
        }
    }
}

impl Drop for Generation {
    /// The last holder of a pool that runs sends its retire to a blocking thread (ruling 30): no async worker joins the
    /// threads of a pool. A pool that a generation shares with another one (a reload) is not retired here, and neither is
    /// one that an operation retired already.
    fn drop(&mut self) {
        if Arc::strong_count(&self.pool) == 1 && !self.pool.is_retired() {
            let pool = self.pool.clone();
            drop(ferrobase_log::spawn_blocking_on(&self.handle, move || pool.retire()));
        }
    }
}

/// The current generation of one `serve` (a value of the start).
pub(crate) struct Live {
    current: RwLock<Arc<Generation>>,
    /// The random id of this start ([`start_id`]): the first part of the id of each pool of the start.
    start: u64,
    /// The count of the replacements: the JS listeners watch it to close the connections of an old generation (spec 8.9,
    /// fact B5 of plan 3c-2). Each swap of a pool is followed by a replacement (an operation, a reload, a grant change).
    replaced: tokio::sync::watch::Sender<u64>,
    /// The pools that operations retired, by the number of their generation (feature `test-support`: the test route shows
    /// their counts).
    #[cfg(feature = "test-support")]
    retired: std::sync::Mutex<Vec<(u64, Arc<Pool>)>>,
}

impl Live {
    /// The live value of a start, with its first generation and the random id of the start ([`start_id`]).
    pub(crate) fn new(first: Generation, start: u64) -> Arc<Live> {
        Arc::new(Live {
            current: RwLock::new(Arc::new(first)),
            start,
            replaced: tokio::sync::watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            retired: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// The id of the pool that serves the generation `number` of a start with the id `start`: the start id, then the
    /// number. A function of the two values, so that the pool of the first generation gets its id before the `Live`.
    pub(crate) fn pool_id_of(start: u64, number: u64) -> ferrobase_js::PoolId {
        ferrobase_js::PoolId { start, index: number }
    }

    /// The id of the pool that serves the generation `number` of this start ([`Live::pool_id_of`]).
    pub(crate) fn pool_id(&self, number: u64) -> ferrobase_js::PoolId {
        Live::pool_id_of(self.start, number)
    }

    /// The current generation. A request reads it once.
    pub(crate) fn current(&self) -> Arc<Generation> {
        self.current.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Replaces the generation (the `swap` of `Database::operation`: no I/O). The old one is dropped after the lock: its
    /// drop, when it is the last, sends its pool to a blocking thread. The watch of [`Live::replaced`] changes after the
    /// lock, so a reader that the change wakes reads the new generation.
    pub(crate) fn replace(&self, next: Arc<Generation>) {
        let old = std::mem::replace(&mut *self.current.write().unwrap_or_else(PoisonError::into_inner), next);
        self.replaced.send_modify(|count| *count += 1);
        drop(old);
    }

    /// A watch that changes after each [`Live::replace`]. It ends when the live value drops.
    pub(crate) fn replaced(&self) -> tokio::sync::watch::Receiver<u64> {
        self.replaced.subscribe()
    }

    /// The next generation after a grant change (plan 4f, ruling 27): `bundle` (the server bundle that the pool now serves,
    /// with the new grants) in the inputs, the operator row `row` in `operator`, and a clone of `inputs.app` with
    /// `App::set_grants` of the new grant. Each other field is kept. A consumer of the inputs (a seed run) and a reload
    /// (which loads the operator rows) then give the new grant, not the old one. The caller holds the one-run mutex.
    pub(crate) fn replace_grants(&self, bundle: Bundle, row: PackageRow, stored: &Grants) {
        let current = self.current();
        let mut app = current.inputs.app.clone();
        app.set_grants(&BTreeMap::from([(row.name.clone(), stored.clone())]));
        let inputs = Arc::new(current.inputs.with_grants(app, bundle));
        let mut operator = current.operator.clone();
        match operator.iter_mut().find(|stored| stored.name == row.name) {
            Some(slot) => *slot = row,
            None => operator.push(row),
        }
        self.replace(Arc::new(current.with_grants(inputs, operator)));
    }

    /// The pool source of `Jobs`, `Cron` and the Rust packages: the current pool (ruling 16).
    pub(crate) fn pool_source(self: &Arc<Self>) -> Arc<dyn Fn() -> Arc<Pool> + Send + Sync> {
        let live = self.clone();
        Arc::new(move || live.current().pool.clone())
    }

    /// The pool of the current generation as a weak [`PoolSource`](ferrobase_packages::rust_package::PoolSource): the Rust packages and the claimed paths reach the pool of
    /// the live generation, not the pool of the start (row 55 of the pre-flight), and the source does not keep `serve` alive.
    pub(crate) fn weak_pool_source(self: &Arc<Self>) -> ferrobase_packages::rust_package::PoolSource {
        let live = Arc::downgrade(self);
        Arc::new(move || live.upgrade().map(|live| live.current().pool.clone()))
    }

    /// The help values source of the route `GET /api/packages/help-values`: the values of the current generation. It holds
    /// the live value weakly, as the other sources of the routes do; a server that stops answers no value.
    pub(crate) fn help_source(self: &Arc<Self>) -> HelpSource {
        let live = Arc::downgrade(self);
        Arc::new(move || live.upgrade().map_or_default(|live| live.current().help_values.clone()))
    }

    /// Keeps a pool that an operation retired, for the test route (feature `test-support`).
    #[cfg(feature = "test-support")]
    pub(crate) fn note_retired(&self, number: u64, pool: Arc<Pool>) {
        self.retired.lock().unwrap_or_else(PoisonError::into_inner).push((number, pool));
    }
}

/// The per-instance cell that `on_commit` reads at each commit (ruling 16, row 74): the pool whose `after` listener gets
/// the commit. The swap of an operation replaces it. It holds the pool weakly: the database holds this cell (through its
/// `on_commit`), and the pool holds the database, so a strong hold would make a cycle that keeps both open.
pub(crate) struct CommitCell {
    pool: RwLock<Weak<Pool>>,
    /// True after the first [`CommitCell::set`]: a pool that is gone from then on is a lost `after` run, which is logged.
    was_set: std::sync::atomic::AtomicBool,
}

impl CommitCell {
    /// A cell with no pool: a commit runs no `after` hook until [`CommitCell::set`].
    pub(crate) fn new() -> Arc<CommitCell> {
        Arc::new(CommitCell { pool: RwLock::new(Weak::new()), was_set: std::sync::atomic::AtomicBool::new(false) })
    }

    /// The pool of the next commits.
    pub(crate) fn set(&self, pool: &Arc<Pool>) {
        *self.pool.write().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(pool);
        self.was_set.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The pool now, when one is set and runs.
    pub(crate) fn pool(&self) -> Option<Arc<Pool>> {
        self.pool.read().unwrap_or_else(PoisonError::into_inner).upgrade()
    }

    /// The listener of `Options::on_commit`: the `after` listener of the pool of the cell at each commit. It never waits.
    pub(crate) fn listener(self: &Arc<Self>) -> impl Fn(Arc<Commit>) + Send + 'static {
        let cell = self.clone();
        move |commit: Arc<Commit>| {
            if let Some(pool) = cell.pool() {
                (pool.after_listener())(commit);
            } else if cell.was_set.load(std::sync::atomic::Ordering::SeqCst) {
                // The generation holds the pool while it serves, so this is a stop or a defect: the `after` runs of the
                // commit are lost, and the log says so.
                tracing::warn!(
                    event = "after_hooks_lost",
                    seq = commit.seq,
                    "after_hooks_lost: the pool of the commits is gone; no after hook runs for this commit"
                );
            }
        }
    }
}

/// The server code of the hub (fact C30, `hub.attach_server_code`): the pool of the current generation at each write.
/// It holds the live value weakly: the hub is held by the start, and the live value holds the pool, which holds the
/// database whose commits reach the hub.
pub(crate) struct LiveCode(pub(crate) Weak<Live>);

impl ServerCode for LiveCode {
    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        match self.0.upgrade() {
            Some(live) => live.current().pool.session(ops),
            None => Err(Busy),
        }
    }

    fn guard(
        &self,
        session: &mut dyn HookSession,
        user: &User,
        origin: &ferrobase_data::Origin,
        ops: &[Op],
        old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        match self.0.upgrade() {
            Some(live) => live.current().pool.guard(session, user, origin, ops, old),
            None => Err(WriteError::Busy),
        }
    }

    /// The pool of the current generation and its generation of the writer, read one time for a sync write (I1 of the
    /// review of Task 12): the session and the guards run on that pool, and the writer refuses the write when an operation
    /// installed another generation before it reaches the write.
    fn pinned(&self) -> Option<(Arc<dyn ServerCode>, u64)> {
        let current = self.0.upgrade()?.current();
        let pool: Arc<dyn ServerCode> = current.pool.clone();
        Some((pool, current.write_stamp))
    }

    /// The seat session of the pool of the current generation. A server that stops is busy: the write is refused.
    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        match self.0.upgrade() {
            Some(live) => live.current().pool.seat_session(),
            None => Err(Busy),
        }
    }

    /// The offboard session of the pool of the current generation. A server that stops is busy: the delete is refused.
    fn offboard_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        match self.0.upgrade() {
            Some(live) => live.current().pool.offboard_session(),
            None => Err(Busy),
        }
    }
}

/// The code source of the data handles over `live`: at each call, the pool of the current generation and its writer
/// generation, read one time ([`LiveCode::pinned`]). The handles of the Rust packages and the record route of
/// `test-server` both take it. It holds `live` weakly, as [`LiveCode`].
pub(crate) fn pinned_code_of(live: &Arc<Live>) -> ferrobase_packages::package_data::CodeSource {
    let code = LiveCode(Arc::downgrade(live));
    crate::rust_runtime::pinned_code(move || code.pinned())
}

/// The test route `GET /_test/live` (feature `test-support`): the number, the build ids and the schema version of the
/// current generation, the generation and the idle runtimes of its pool, and the counts of each pool that an operation
/// retired.
#[cfg(feature = "test-support")]
pub(crate) fn test_router(live: Weak<Live>) -> axum::Router {
    let state = move || -> serde_json::Value {
        let Some(live) = live.upgrade() else { return serde_json::json!({ "error": "the server stops" }) };
        let current = live.current();
        let retired: Vec<serde_json::Value> = live
            .retired
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(number, pool)| {
                let counts = pool.counts();
                let (write_threads, shared_threads) = pool.threads_for_tests();
                serde_json::json!({
                    "generation": number,
                    "retired": pool.is_retired(),
                    "writeThreads": write_threads,
                    "sharedThreads": shared_threads,
                    "sharedCalls": counts.shared_calls,
                    "serverSessions": counts.server_sessions,
                })
            })
            .collect();
        serde_json::json!({
            "number": current.number,
            "buildId": current.build_id,
            "clientBuildId": current.client_build_id,
            "schemaVersion": current.schema_version,
            "pool": current.pool.generation(),
            "idleRuntimes": current.pool.idle_runtimes_for_tests(),
            "retired": retired,
        })
    };
    let state = Arc::new(state);
    axum::Router::new().route(
        "/_test/live",
        axum::routing::get(move || {
            let state = state.clone();
            async move { axum::Json(state()) }
        }),
    )
}
