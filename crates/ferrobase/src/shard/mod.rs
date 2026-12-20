//! A shard: one process that serves many orgs (plan 9-1, Task 5). The shard is passive: it holds no list of orgs, routes
//! no host name, holds no TLS key and has no idle timer. A supervisor opens each org over the private config socket
//! ([`config`]), gives the HTTP requests of the orgs on the HTTP socket (Task 7) and their listener connections on the
//! listener socket (Task 8).
//!
//! [`run`] is the command `ferrobase shard`: it checks the directory of each socket (ruling 5), binds the three
//! sockets, prints the ready line (ruling 6), and serves until SIGTERM or SIGINT (ruling 23) or until the kept runtimes
//! of all orgs pass `shard.maxKeptRuntimes` (ruling 12, exit 70). [`Shard`] is the table of the orgs: the lib API that
//! the command and the tests in the process use.
//!
//! Until Task 7 and Task 8, the HTTP socket and the listener socket are bound and in the ready line, but each connection
//! that they accept is closed with no byte.

mod config;
pub mod protocol;
mod slot;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context as _, bail};
use ferrobase_js::EngineCounts;
use ferrobase_sync::server::CLOSE_SERVICE_RESTART;
use futures_util::{
    FutureExt as _,
    future::{BoxFuture, Shared},
};
pub use slot::{OrgApp, OrgCounters, OrgSlot};

use crate::{
    AuthServe, Embedding, Instance, InstanceSpec, Opened, Settings,
    shard_settings::{OrgLayers, OrgSizes, ShardSettings},
};
use protocol::{Ceilings, OrgReport, ShardReport};

/// The exit code of a shard whose stop did not end in order, or whose kept runtimes passed their bound (rulings 10, 12
/// and 23).
pub const EXIT_STOP_FAILED: u8 = 70;

/// The longest name of an org: a DNS label.
const MAX_ORG_NAME: usize = 63;

/// The name of an org (ruling 4): `^[a-z0-9][a-z0-9-]{0,62}$`, a DNS label, because the supervisor uses it as a host
/// label.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OrgName(String);

impl OrgName {
    /// The name `text`.
    ///
    /// # Errors
    ///
    /// `invalid_org` for a text that is not a DNS label of lower case letters, digits and hyphens.
    pub fn parse(text: &str) -> Result<OrgName, ShardError> {
        let bytes = text.as_bytes();
        let first = bytes.first().is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
        let rest = bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-');
        if first && rest && bytes.len() <= MAX_ORG_NAME {
            return Ok(OrgName(text.to_string()));
        }
        let shown: String = text.chars().take(MAX_ORG_NAME + 1).collect();
        Err(ShardError::new(
            ShardCode::InvalidOrg,
            format!("the org name {shown:?} is not a DNS label: 1 to 63 lower case letters, digits and hyphens, not first a hyphen"),
        ))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for OrgName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The open of one org (ruling 7): its name, its app, its data directory, its build, and the settings and the env file of
/// the supervisor.
#[derive(Clone)]
pub struct OpenRequest {
    /// The name of the org.
    pub org: OrgName,
    /// The app directory.
    pub app_dir: PathBuf,
    /// The data directory of the org.
    pub data: PathBuf,
    /// The directory of `ferrobase build` that the org serves (ruling 2b).
    pub prebuilt: PathBuf,
    /// The settings of the supervisor, by key.
    pub set: BTreeMap<String, String>,
    /// The env file of the supervisor.
    pub env_file: PathBuf,
}

/// The keys of `set` only: a value of the supervisor must not be in a log.
impl std::fmt::Debug for OpenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenRequest")
            .field("org", &self.org)
            .field("app_dir", &self.app_dir)
            .field("data", &self.data)
            .field("prebuilt", &self.prebuilt)
            .field("set", &self.set.keys().collect::<Vec<_>>())
            .field("env_file", &self.env_file)
            .finish()
    }
}

impl OpenRequest {
    /// The request of the body `body` of `POST /shard/open`.
    ///
    /// # Errors
    ///
    /// `invalid_org` for a name that is not a DNS label; `invalid_request` for a path that is not absolute (the shard
    /// must not read a path from its own working directory).
    pub fn from_body(body: protocol::OpenBody) -> Result<OpenRequest, ShardError> {
        let org = OrgName::parse(&body.org)?;
        for (name, path) in [("appDir", &body.app_dir), ("data", &body.data), ("prebuilt", &body.prebuilt), ("envFile", &body.env_file)] {
            if !path.is_absolute() {
                return Err(ShardError::invalid_request(format!("{name} is {}, which is not an absolute path", path.display())));
            }
        }
        Ok(OpenRequest { org, app_dir: body.app_dir, data: body.data, prebuilt: body.prebuilt, set: body.set, env_file: body.env_file })
    }
}

/// The code of a refusal of a shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShardCode {
    /// The name of the org is not a DNS label (ruling 4).
    InvalidOrg,
    /// The body of a request is not valid.
    InvalidRequest,
    /// The org is open already.
    AlreadyOpen,
    /// Another org of this shard, or another process, holds the data directory (ruling 10).
    DataDirLocked,
    /// The shard has `shard.maxOrgs` orgs (ruling 12).
    ShardFull,
    /// The memory of the orgs and of this one is above `shard.memoryMb` (ruling 12).
    MemoryFull,
    /// The stop of the shard runs.
    Stopping,
    /// A file of the org names a key of the shard (ruling 8).
    ShardLevelKey,
    /// The org has a JS listener, which a shard cannot serve (ruling 20).
    ListenerInShard,
    /// The open names no build that the org can serve (ruling 2b).
    PrebuiltRequired,
    /// A file of the org points an egress target at a loopback or private host.
    PrivateTarget,
    /// The supervisor gave a value that an org of a shard cannot use.
    InvalidConfig,
    /// The boot of the org failed for another cause, or panicked (ruling 9).
    OpenFailed,
    /// The stop of an org did not end in order (ruling 10).
    StopFailed,
}

impl ShardCode {
    /// The codes that an error of `Instance::open` can start with, and their values here.
    const OF_OPEN: [(&'static str, ShardCode); 6] = [
        ("data_dir_locked", ShardCode::DataDirLocked),
        ("shard_level_key", ShardCode::ShardLevelKey),
        ("listener_in_shard", ShardCode::ListenerInShard),
        ("prebuilt_required", ShardCode::PrebuiltRequired),
        ("private_target", ShardCode::PrivateTarget),
        ("invalid_config", ShardCode::InvalidConfig),
    ];

    /// The code as text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ShardCode::InvalidOrg => "invalid_org",
            ShardCode::InvalidRequest => "invalid_request",
            ShardCode::AlreadyOpen => "already_open",
            ShardCode::DataDirLocked => "data_dir_locked",
            ShardCode::ShardFull => "shard_full",
            ShardCode::MemoryFull => "memory_full",
            ShardCode::Stopping => "stopping",
            ShardCode::ShardLevelKey => "shard_level_key",
            ShardCode::ListenerInShard => "listener_in_shard",
            ShardCode::PrebuiltRequired => "prebuilt_required",
            ShardCode::PrivateTarget => "private_target",
            ShardCode::InvalidConfig => "invalid_config",
            ShardCode::OpenFailed => "open_failed",
            ShardCode::StopFailed => "stop_failed",
        }
    }

    /// The HTTP status of the code on the config socket.
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            ShardCode::InvalidOrg
            | ShardCode::InvalidRequest
            | ShardCode::ShardLevelKey
            | ShardCode::ListenerInShard
            | ShardCode::PrebuiltRequired
            | ShardCode::PrivateTarget
            | ShardCode::InvalidConfig => 400,
            ShardCode::AlreadyOpen | ShardCode::DataDirLocked => 409,
            ShardCode::ShardFull | ShardCode::MemoryFull | ShardCode::Stopping => 503,
            ShardCode::OpenFailed | ShardCode::StopFailed => 500,
        }
    }
}

/// A refusal of a shard: its code and a text for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardError {
    /// The code.
    pub code: ShardCode,
    /// The text.
    pub message: String,
}

impl ShardError {
    /// A refusal with `code` and `message`.
    #[must_use]
    pub fn new(code: ShardCode, message: impl Into<String>) -> ShardError {
        ShardError { code, message: message.into() }
    }

    /// An `invalid_request`.
    #[must_use]
    pub fn invalid_request(message: impl Into<String>) -> ShardError {
        ShardError::new(ShardCode::InvalidRequest, message)
    }

    /// The refusal of an error of `Instance::open`: the code that a cause of the error starts with, else `open_failed`.
    fn of_open(error: &anyhow::Error) -> ShardError {
        let code = error
            .chain()
            .find_map(|cause| {
                let text = cause.to_string();
                ShardCode::OF_OPEN.iter().find(|(prefix, _)| text.starts_with(prefix)).map(|(_, code)| *code)
            })
            .unwrap_or(ShardCode::OpenFailed);
        ShardError::new(code, format!("{error:#}"))
    }
}

impl std::fmt::Display for ShardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ShardError {}

/// The boot of one org, which each concurrent open of the org awaits (ruling 9).
type Boot = Shared<BoxFuture<'static, Result<(), ShardError>>>;

/// An org whose boot runs.
struct Opening {
    boot: Boot,
    /// The memory that the open counts, in MiB.
    need_mb: u64,
}

/// The table of the orgs of a shard.
#[derive(Default)]
struct Table {
    slots: HashMap<OrgName, OrgSlot>,
    opening: HashMap<OrgName, Opening>,
    /// True after the stop started: each open is refused with `stopping`.
    stopping: bool,
}

/// The seams of the tests of a shard (feature `test-support`).
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Default)]
pub struct ShardSeams {
    /// Each boot logs `org_boot_held` and waits for [`Shard::release_boot_for_tests`].
    pub hold_boots: bool,
    /// After each open, the engine of the org counts this many kept runtimes.
    pub kept_at_open: usize,
}

/// The parts of a shard that its boots and its watchers share.
struct Inner {
    table: Mutex<Table>,
    settings: ShardSettings,
    log_routes: ferrobase_log::LogRoutes,
    /// True when the kept runtimes of all orgs passed `shard.maxKeptRuntimes`.
    kept_over: tokio::sync::watch::Sender<bool>,
    #[cfg(feature = "test-support")]
    seams: ShardSeams,
    #[cfg(feature = "test-support")]
    held_boots: Arc<tokio::sync::Semaphore>,
}

/// The table of the orgs of a shard, its ceilings and its log. Its org table, counters and ceilings are fields of this
/// value: a process can hold more than one shard.
pub struct Shard {
    inner: Arc<Inner>,
}

impl Shard {
    /// A shard with no org, with the ceilings and the org sizes of `settings`. Each org gets its own delivery in
    /// `log_routes`, whose dispatch is the global subscriber of the process.
    #[must_use]
    pub fn new(settings: ShardSettings, log_routes: ferrobase_log::LogRoutes) -> Shard {
        Shard {
            inner: Arc::new(Inner {
                table: Mutex::new(Table::default()),
                settings,
                log_routes,
                kept_over: tokio::sync::watch::Sender::new(false),
                #[cfg(feature = "test-support")]
                seams: ShardSeams::default(),
                #[cfg(feature = "test-support")]
                held_boots: Arc::new(tokio::sync::Semaphore::new(0)),
            }),
        }
    }

    /// A shard as [`Shard::new`], with the seams of the tests.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_seams(settings: ShardSettings, log_routes: ferrobase_log::LogRoutes, seams: ShardSeams) -> Shard {
        let mut shard = Shard::new(settings, log_routes);
        if let Some(inner) = Arc::get_mut(&mut shard.inner) {
            inner.seams = seams;
        }
        shard
    }

    /// Lets one held boot go on ([`ShardSeams::hold_boots`]).
    #[cfg(feature = "test-support")]
    pub fn release_boot_for_tests(&self) {
        self.inner.held_boots.add_permits(1);
    }

    /// The settings of the shard.
    #[must_use]
    pub fn settings(&self) -> &ShardSettings {
        &self.inner.settings
    }

    /// Opens the org of `request`: the checks of the table, then one boot of an `Instance` with `Supervised`, with the
    /// `set` of the request and the sizes of the shard. A second open of an org whose boot runs awaits the same boot
    /// (ruling 9). The boot runs to its end when the caller goes away.
    ///
    /// # Errors
    ///
    /// `stopping`, `already_open`, `shard_full` (`shard.maxOrgs`), `memory_full` (`shard.memoryMb`); a refusal of the
    /// open (`data_dir_locked`, `shard_level_key`, `prebuilt_required`, …); `open_failed` for another failure or a
    /// panic of the boot.
    pub async fn open(&self, request: OpenRequest) -> Result<(), ShardError> {
        let org = request.org.clone();
        let need = need_mb(&self.inner.settings.org);
        let boot = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            if table.stopping {
                return Err(ShardError::new(ShardCode::Stopping, "the shard stops: it opens no org"));
            }
            if table.slots.contains_key(&org) {
                return Err(ShardError::new(ShardCode::AlreadyOpen, format!("the org {org} is open already")));
            }
            if let Some(opening) = table.opening.get(&org) {
                tracing::info!(event = "open_joined", %org, "an open of the org waits for the boot that runs");
                opening.boot.clone()
            } else {
                let settings = &self.inner.settings;
                let count = table.slots.len() + table.opening.len();
                if count >= settings.max_orgs {
                    return Err(ShardError::new(
                        ShardCode::ShardFull,
                        format!("the shard has {count} orgs, its ceiling shard.maxOrgs: it opens no other org"),
                    ));
                }
                let used = used_mb(&table);
                if used.saturating_add(need) > settings.memory_mb {
                    return Err(ShardError::new(
                        ShardCode::MemoryFull,
                        format!(
                            "the orgs of the shard count {used} MiB and this org {need} MiB: more than shard.memoryMb ({} MiB)",
                            settings.memory_mb
                        ),
                    ));
                }
                let boot = Inner::start_boot(&self.inner, request, need);
                table.opening.insert(org, Opening { boot: boot.clone(), need_mb: need });
                boot
            }
        };
        boot.await
    }

    /// The report of each org, by name.
    #[must_use]
    pub fn orgs(&self) -> Vec<OrgReport> {
        let table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut orgs: Vec<OrgReport> = table.slots.values().map(|slot| slot.app().report(slot.state())).collect();
        orgs.sort_by(|a, b| a.org.cmp(&b.org));
        orgs
    }

    /// The totals of the orgs and the ceilings of the shard.
    #[must_use]
    pub fn stats(&self) -> ShardReport {
        let orgs = self.orgs();
        let table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
        let settings = &self.inner.settings;
        ShardReport {
            orgs: orgs.len(),
            opening: table.opening.len(),
            requests: orgs.iter().map(|org| org.requests).sum(),
            request_nanos: orgs.iter().map(|org| org.request_nanos).sum(),
            sockets: orgs.iter().map(|org| org.sockets).sum(),
            listener_conns: orgs.iter().map(|org| org.listener_conns).sum(),
            kept_runtimes: orgs.iter().map(|org| org.kept_runtimes).sum(),
            memory_mb: used_mb(&table),
            stopping: table.stopping,
            ceilings: Ceilings {
                max_orgs: settings.max_orgs,
                max_kept_runtimes: settings.max_kept_runtimes,
                memory_mb: settings.memory_mb,
            },
        }
    }

    /// Resolves when the kept runtimes of all orgs passed `shard.maxKeptRuntimes` (ruling 12): the shard must then stop
    /// with exit 70.
    pub async fn kept_past_bound(&self) {
        let mut over = self.inner.kept_over.subscribe();
        if over.wait_for(|over| *over).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// The stop of the shard (ruling 23): each open is refused from now on, each boot that runs ends, then each org
    /// closes in order, all in parallel. Its sync sockets get 1012 ("service restart"), so that their clients connect
    /// again at once.
    ///
    /// # Errors
    ///
    /// `stop_failed` with each org whose stop did not end in order (ruling 10).
    pub async fn stop(&self) -> Result<(), ShardError> {
        let boots: Vec<Boot> = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.stopping = true;
            table.opening.values().map(|opening| opening.boot.clone()).collect()
        };
        // An org whose boot ends now takes its slot: it closes below with the others.
        futures_util::future::join_all(boots).await;
        let apps: Vec<Arc<OrgApp>> = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            table
                .slots
                .values_mut()
                .map(|slot| {
                    let app = Arc::clone(slot.app());
                    *slot = OrgSlot::Closing(Arc::clone(&app));
                    app
                })
                .collect()
        };
        let closes = apps.iter().map(|app| async move { (app, app.close(CLOSE_SERVICE_RESTART).await) });
        let mut failed = Vec::new();
        for (app, closed) in futures_util::future::join_all(closes).await {
            let org = app.name();
            match closed {
                Ok(()) => tracing::info!(event = "org_closed", %org, "the org closed in order"),
                Err(error) => {
                    tracing::error!(event = "org_stop_failed", %org, %error, "the stop of the org did not end in order");
                    failed.push(format!("{org}: {error}"));
                }
            }
        }
        self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).slots.clear();
        if failed.is_empty() { Ok(()) } else { Err(ShardError::new(ShardCode::StopFailed, failed.join("; "))) }
    }
}

impl Inner {
    /// Starts the boot of the org of `request` on a task of its own, and gives the future that each open of the org
    /// awaits. The task runs to its end also when no open waits for it any more; a panic of the task fails its opens
    /// with `open_failed` and nothing else (ruling 9).
    fn start_boot(inner: &Arc<Inner>, request: OpenRequest, need: u64) -> Boot {
        let org = request.org.clone();
        // A detached task: the boot is of the org, not of the request that started it. The open enters the `org` span
        // of the org itself.
        let task = ferrobase_log::spawn_detached(Inner::boot(Arc::clone(inner), request, need));
        async move {
            match task.await {
                Ok(result) => result,
                Err(error) => {
                    let what = if error.is_panic() { "panicked" } else { "was cancelled" };
                    tracing::error!(event = "org_boot_failed", %org, "the boot of the org {what}");
                    Err(ShardError::new(ShardCode::OpenFailed, format!("the boot of the org {org} {what}")))
                }
            }
        }
        .boxed()
        .shared()
    }

    /// The boot of one org: the open of its instance, then its slot in the table and the watch of its kept runtimes. Its
    /// entry in `opening` goes at its end, also at a refusal and at a panic.
    async fn boot(inner: Arc<Inner>, request: OpenRequest, need: u64) -> Result<(), ShardError> {
        let org = request.org.clone();
        let mut leave = LeaveOpening { inner: &inner, org: Some(org.clone()) };
        tracing::info!(event = "org_boot", %org, "the boot of an org starts");
        #[cfg(feature = "test-support")]
        if inner.seams.hold_boots {
            tracing::info!(event = "org_boot_held", %org, "the boot of the org waits for a line on stdin (--test-hold-boot)");
            if let Ok(permit) = inner.held_boots.acquire().await {
                permit.forget();
            }
        }
        let counts = EngineCounts::new();
        let Opened { instance, .. } = match inner.open_instance(&request, Arc::clone(&counts)).await {
            Ok(opened) => opened,
            Err(error) => {
                let refusal = ShardError::of_open(&error);
                tracing::warn!(event = "org_open_refused", %org, code = refusal.code.as_str(), "the open of the org failed: {error:#}");
                return Err(refusal);
            }
        };
        let app = Arc::new(OrgApp::new(org.clone(), instance, counts, need, now_ms()));
        {
            let mut table = inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.opening.remove(&org);
            table.slots.insert(org.clone(), OrgSlot::Open(Arc::clone(&app)));
        }
        leave.org = None;
        tracing::info!(event = "org_open", %org, "the org is open");
        #[cfg(feature = "test-support")]
        for _ in 0..inner.seams.kept_at_open {
            app.engine_counts().note_kept_for_tests();
        }
        // A worker of the shard: detached, so that its lines are of the shard, not of the org.
        let watcher = ferrobase_log::spawn_detached(Inner::watch_kept(Arc::clone(&inner), Arc::clone(app.engine_counts())));
        app.set_watcher(watcher.abort_handle());
        Ok(())
    }

    /// Opens the `Instance` of `request` with `Supervised`: the `set` of the request with the sizes of the shard above
    /// it, and the log routes of the shard.
    async fn open_instance(&self, request: &OpenRequest, counts: Arc<EngineCounts>) -> anyhow::Result<Opened> {
        let layers = OrgLayers::new(request.set.clone(), request.env_file.clone()).with_sizes(&self.settings.org);
        let spec = InstanceSpec {
            app_dir: &request.app_dir,
            data: &request.data,
            prebuilt: Some(&request.prebuilt),
            source_maps: false,
            settings: Settings::default(),
            auth: AuthServe::product(),
            engine_counts: counts,
            embedding: Embedding::Supervised { org: request.org.as_str().to_string(), layers, log_routes: self.log_routes.clone() },
        };
        Instance::open(spec).await
    }

    /// Adds the kept runtimes of the org of `counts` to the sum of the shard at each change, until the close of the org
    /// ends the task.
    async fn watch_kept(inner: Arc<Inner>, counts: Arc<EngineCounts>) {
        loop {
            let seen = counts.kept();
            inner.check_kept();
            Arc::clone(&counts).kept_above(seen).await;
        }
    }

    /// Marks the shard over its bound when the kept runtimes of all orgs pass `shard.maxKeptRuntimes` (ruling 12).
    fn check_kept(&self) {
        let kept: usize = {
            let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.slots.values().map(|slot| slot.app().kept()).sum()
        };
        let bound = self.settings.max_kept_runtimes;
        if kept > bound && !self.kept_over.send_replace(true) {
            tracing::error!(
                event = "kept_runtimes_past_bound",
                kept,
                bound,
                "the orgs of the shard kept more runtimes aside than shard.maxKeptRuntimes; the shard must stop"
            );
        }
    }
}

/// Takes the entry of an org out of `opening` at its drop, unless the boot gave the org its slot (`org` is then
/// `None`): a boot that fails or panics leaves no entry, so that a later open boots again.
struct LeaveOpening<'a> {
    inner: &'a Inner,
    org: Option<OrgName>,
}

impl Drop for LeaveOpening<'_> {
    fn drop(&mut self) {
        if let Some(org) = self.org.take() {
            self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).opening.remove(&org);
        }
    }
}

/// The memory that the orgs of `table` count, open and opening, in MiB.
fn used_mb(table: &Table) -> u64 {
    let open = table.slots.values().map(|slot| slot.app().need_mb());
    let opening = table.opening.values().map(|opening| opening.need_mb);
    open.chain(opening).fold(0, u64::saturating_add)
}

/// The memory that an org of the sizes `sizes` counts, in MiB (the need of `memory::pool_need_bytes`): one runtime of
/// each write runtime and one call place of each shared thread. It counts limits, not use (ruling 12).
fn need_mb(sizes: &OrgSizes) -> u64 {
    let wide = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    let runtimes = wide(sizes.write_runtimes).saturating_mul(wide(sizes.runtime_memory_mb));
    let calls = wide(sizes.shared_threads).saturating_mul(wide(sizes.shared_call_memory_mb));
    runtimes.saturating_add(calls)
}

/// The clock time now, in ms since the Unix epoch.
fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// The arguments of `ferrobase shard`.
#[derive(Debug, Clone)]
pub struct ShardArgs {
    /// The path of the config socket.
    pub config_socket: PathBuf,
    /// The path of the HTTP socket.
    pub http_socket: PathBuf,
    /// The path of the listener socket.
    pub listen_socket: PathBuf,
    /// Each `--set shard.<key>=<value>`.
    pub set: Vec<(String, String)>,
    /// The seams of the tests.
    #[cfg(feature = "test-support")]
    pub seams: ShardSeams,
}

/// The command `ferrobase shard`: the settings of the shard, the check of the directory of each socket (ruling 5), the
/// bind of the three sockets, the ready line on stdout (ruling 6), then the service until SIGTERM or SIGINT, or until the
/// kept runtimes pass their bound. `log_routes` is the global subscriber of the process. Gives the exit code: 0 after a
/// stop in order; 70 after a stop that failed, or after the kept runtimes passed their bound.
///
/// # Errors
///
/// A value of `--set` that is not a key `shard.*` or not valid; a socket path that is not absolute, that names the path
/// of another socket, or that is not a socket file; a socket directory that does not exist, is not a directory, belongs
/// to another user or has a mode other than 0700; a socket that cannot be bound; a ready line that cannot be written.
pub async fn run(args: ShardArgs, log_routes: ferrobase_log::LogRoutes) -> anyhow::Result<u8> {
    let settings = shard_settings_of(&args.set)?;
    let paths = [args.config_socket.clone(), args.http_socket.clone(), args.listen_socket.clone()];
    let euid = nix::unistd::geteuid().as_raw();
    for (index, path) in paths.iter().enumerate() {
        check_socket_path(path, euid)?;
        if paths[..index].contains(path) {
            bail!("the socket path {} is given for two sockets", path.display());
        }
    }
    // Before the ready line: a SIGTERM after it always reaches the stop.
    let stop = crate::stop_signal().context("the shard cannot catch SIGTERM and SIGINT")?;
    let config_listener = bind_socket(&args.config_socket)?;
    let http_listener = bind_socket(&args.http_socket)?;
    let listen_listener = bind_socket(&args.listen_socket)?;
    #[cfg(feature = "test-support")]
    let shard = Arc::new(Shard::with_seams(settings, log_routes, args.seams.clone()));
    #[cfg(not(feature = "test-support"))]
    let shard = Arc::new(Shard::new(settings, log_routes));
    #[cfg(feature = "test-support")]
    if args.seams.hold_boots {
        let released = Arc::downgrade(&shard);
        ferrobase_log::spawn_detached(async move {
            let mut lines = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(tokio::io::stdin()));
            while let Ok(Some(_)) = lines.next_line().await {
                match released.upgrade() {
                    Some(shard) => shard.release_boot_for_tests(),
                    None => break,
                }
            }
        });
    }
    // Workers of the whole process: detached, with no span of an org.
    let config = ferrobase_log::spawn_detached(axum::serve(config_listener, config::router(shard.clone())).into_future());
    let http = ferrobase_log::spawn_detached(close_each("http", http_listener));
    let listen = ferrobase_log::spawn_detached(close_each("listen", listen_listener));
    let ready = protocol::Ready {
        event: protocol::READY_EVENT.to_string(),
        config_socket: args.config_socket.clone(),
        http_socket: args.http_socket.clone(),
        listen_socket: args.listen_socket.clone(),
    };
    {
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{}", serde_json::to_string(&ready)?)?;
        stdout.flush()?;
    }
    tracing::info!(event = "shard_ready", "the shard is ready");
    let kept_over = tokio::select! {
        signal = stop => {
            tracing::info!(event = "shard_stop", %signal, "the shard stops");
            false
        }
        () = shard.kept_past_bound() => true,
    };
    // The shard stops accepting on its three sockets, and their files go.
    for task in [config.abort_handle(), http.abort_handle(), listen.abort_handle()] {
        task.abort();
    }
    for path in &paths {
        if let Err(error) = std::fs::remove_file(path) {
            tracing::warn!(path = %path.display(), %error, "the socket file cannot be removed");
        }
    }
    let stopped = shard.stop().await;
    if let Err(error) = &stopped {
        tracing::error!(event = "shard_stop_failed", %error, "the stop of the shard did not end in order");
    }
    Ok(if kept_over || stopped.is_err() { EXIT_STOP_FAILED } else { 0 })
}

/// The settings of the shard from its `--set` values: each key must be a key `shard.*`. The settings of an org come in
/// its open, never from the command line or the environment of the shard.
fn shard_settings_of(set: &[(String, String)]) -> anyhow::Result<ShardSettings> {
    if let Some((key, _)) = set.iter().find(|(key, _)| !key.starts_with("shard.")) {
        bail!("--set {key}: the shard takes only the keys shard.*; the supervisor gives each setting of an org in its open");
    }
    let registry = crate::serve_settings::registry()?;
    let layers = ferrobase_config::Layers { set_flags: set.to_vec(), ..ferrobase_config::Layers::default() };
    ShardSettings::resolve(&layers, &registry)
}

/// Checks a socket path (ruling 5): it is absolute, and its directory exists, is a directory (not a link), belongs to
/// the user `euid` and has the mode 0700, so that no other user can reach the socket.
///
/// # Errors
///
/// Each check that fails, with the path.
fn check_socket_path(path: &Path, euid: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    if !path.is_absolute() {
        bail!("the socket path {} is not absolute", path.display());
    }
    let Some(dir) = path.parent() else { bail!("the socket path {} has no directory", path.display()) };
    let meta = std::fs::symlink_metadata(dir).with_context(|| format!("the socket directory {} cannot be read", dir.display()))?;
    if !meta.is_dir() {
        bail!("the socket directory {} is not a directory", dir.display());
    }
    if meta.uid() != euid {
        bail!("the socket directory {} belongs to the user {}, not to the user of the shard ({euid})", dir.display(), meta.uid());
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o700 {
        bail!("the socket directory {} has the mode {mode:04o}; it must have the mode 0700", dir.display());
    }
    Ok(())
}

/// Binds a Unix socket at `path` with the mode 0600. A socket file of an earlier process at the path is removed: the
/// directory is private to this user.
///
/// # Errors
///
/// A file at the path that is not a socket; a bind or a change of the mode that fails.
fn bind_socket(path: &Path) -> anyhow::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            std::fs::remove_file(path).with_context(|| format!("the old socket {} cannot be removed", path.display()))?;
        }
        Ok(_) => bail!("the socket path {} names a file that is not a socket", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(anyhow::Error::new(error).context(format!("the socket path {} cannot be read", path.display()))),
    }
    let listener = tokio::net::UnixListener::bind(path).with_context(|| format!("the socket {} cannot be bound", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("the mode of the socket {} cannot be set", path.display()))?;
    Ok(listener)
}

/// The accept loop of a socket whose service comes later (the HTTP socket in Task 7, the listener socket in Task 8):
/// each connection is closed with no byte.
async fn close_each(socket: &'static str, listener: tokio::net::UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => drop(stream),
            Err(error) => {
                tracing::warn!(socket, %error, "an accept of the shard failed");
                // A failure such as too many open files repeats at once: a short pause keeps the loop from a busy spin.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ruling 4: the twins of `a_bad_org_name_is_invalid_org` (`tests/shard_open.rs`): each DNS label passes, each other
    /// text is `invalid_org`.
    #[test]
    fn an_org_name_is_a_dns_label() {
        for name in ["a", "0", "acme", "a-b", "9-lives", &"a".repeat(63)] {
            assert_eq!(OrgName::parse(name).map(|name| name.as_str().to_string()), Ok(name.to_string()), "{name}");
        }
        for name in ["", "-a", "Acme", "a_b", "a.b", "a/b", "../a", "a b", "é", &"a".repeat(64)] {
            assert_eq!(OrgName::parse(name).map_err(|error| error.code), Err(ShardCode::InvalidOrg), "{name:?}");
        }
    }

    /// An error of the open gives the code that a cause starts with; another error is `open_failed`.
    #[test]
    fn the_code_of_an_open_error() {
        let locked = anyhow::anyhow!("data_dir_locked: the data directory is in use").context("the start failed");
        assert_eq!(ShardError::of_open(&locked).code, ShardCode::DataDirLocked);
        let other = anyhow::anyhow!("the disk is full");
        assert_eq!(ShardError::of_open(&other).code, ShardCode::OpenFailed);
    }

    /// The shard starts the open of an instance on a task of its own, and holds the instance in a table that its tasks
    /// share: the instance, its open and its close are `Send` (Task 1 left this to Task 5). A change that breaks it does
    /// not compile.
    #[test]
    fn the_instance_its_open_and_its_close_are_send() {
        fn send<T: Send + Sync>() {}
        fn open_is_send(spec: InstanceSpec<'static>) -> impl std::future::Future + Send {
            Instance::open(spec)
        }
        fn close_is_send(instance: Instance) -> impl std::future::Future + Send {
            instance.close(CLOSE_SERVICE_RESTART)
        }
        send::<OrgApp>();
        let _ = (open_is_send, close_is_send);
    }

    /// Ruling 12: the need of an org of the default sizes: 2 write runtimes of 64 MiB and 1 call place of 16 MiB.
    #[test]
    fn the_need_of_an_org() {
        assert_eq!(need_mb(&OrgSizes::default()), 2 * 64 + 16);
    }
}
