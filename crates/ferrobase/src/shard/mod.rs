//! A shard: one process that serves many orgs (plan 9-1, Task 5). The shard is passive: it holds no list of orgs, routes
//! no host name, holds no TLS key and has no idle timer. A supervisor opens each org over the private config socket
//! (`config`), gives the HTTP requests of the orgs on the HTTP socket ([`serve_http`], Task 7) and their listener
//! connections on the listener socket (Task 8).
//!
//! [`run`] is the command `ferrobase shard`: it checks the directory of each socket (ruling 5), binds the three
//! sockets, prints the ready line (ruling 6), and serves until SIGTERM or SIGINT (ruling 23), until the kept runtimes
//! of all orgs pass `shard.maxKeptRuntimes` (ruling 12, exit 70), or until the stop of an org fails or the writer of an
//! org dies (ruling 10, exit 70). [`Shard`] is the table of the orgs: the lib API that the command and the tests in the
//! process use. The close of one org, its read-only mode and its snapshot are in `shard/close.rs` (Task 6). The listener
//! socket ([`serve_listen`], Task 8) gives each protocol connection to the listener of its org, and the long poll
//! `/org/events` ([`Shard::next_events`]) gives the supervisor the events of each org.

mod close;
mod config;
mod events;
mod http;
mod listen;
mod slot;

/// The messages of the three sockets of a shard: the crate `ferrobase-shard-protocol`, which the router uses with no
/// link to the server (plan 9-2, ruling 24).
pub use ferrobase_shard_protocol as protocol;

#[cfg(feature = "test-support")]
pub use crate::instance::HEADERS_PATH_FOR_TESTS;
pub use close::READ_ONLY_HOOKS_LIMIT;
pub use config::router as config_router;
pub use events::EVENTS_WAIT;
pub use http::{PEER as HTTP_PEER, TRUSTED_PROXY, serve as serve_http};
pub use listen::{PREAMBLE_LIMIT, serve as serve_listen};
#[cfg(feature = "test-support")]
pub use slot::HOLD_PATH_FOR_TESTS;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context as _, bail};
use ferrobase_convert::service::WorkerCommand;
use ferrobase_js::EngineCounts;
use ferrobase_sync::server::CLOSE_SERVICE_RESTART;
use futures_util::{
    FutureExt as _,
    future::{BoxFuture, Shared},
};
pub use slot::{OrgApp, OrgCounters, OrgSlot};

use crate::{
    AuthServe, Embedding, Instance, InstanceSpec, Opened, Settings, StartRefusal,
    shard_settings::{OrgLayers, OrgSizes, ShardSettings},
};
use protocol::{Ceilings, OrgReport, ShardReport};

/// The exit code of a shard whose stop did not end in order, or whose kept runtimes passed their bound (rulings 10, 12
/// and 23).
pub const EXIT_STOP_FAILED: u8 = 70;

/// The key of the public URL of an org: the `set` of each open must give it.
const PUBLIC_URL_KEY: &str = "http.publicUrl";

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
        if protocol::is_org_name(text) {
            return Ok(OrgName(text.to_string()));
        }
        let shown: String = text.chars().take(protocol::MAX_ORG_NAME + 1).collect();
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
#[derive(Clone, PartialEq, Eq)]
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
    /// must not read a path from its own working directory), and for a `set` with no `http.publicUrl` (the final ruling
    /// M6: the supervisor owns the host name of each org, and no file of the org may give it).
    pub fn from_body(body: protocol::OpenBody) -> Result<OpenRequest, ShardError> {
        let org = OrgName::parse(&body.org)?;
        for (name, path) in [("appDir", &body.app_dir), ("data", &body.data), ("prebuilt", &body.prebuilt), ("envFile", &body.env_file)] {
            if !path.is_absolute() {
                return Err(ShardError::invalid_request(format!("{name} is {}, which is not an absolute path", path.display())));
            }
        }
        if !body.set.contains_key(PUBLIC_URL_KEY) {
            return Err(ShardError::invalid_request(format!(
                "set has no {PUBLIC_URL_KEY}: the supervisor must give the public URL of each org"
            )));
        }
        Ok(OpenRequest { org, app_dir: body.app_dir, data: body.data, prebuilt: body.prebuilt, set: body.set, env_file: body.env_file })
    }

    /// The name (in the body of the open) of the first field where `other` differs from this request, if any.
    fn first_difference(&self, other: &OpenRequest) -> Option<&'static str> {
        [
            ("appDir", self.app_dir == other.app_dir),
            ("data", self.data == other.data),
            ("prebuilt", self.prebuilt == other.prebuilt),
            ("set", self.set == other.set),
            ("envFile", self.env_file == other.env_file),
        ]
        .into_iter()
        .find(|(_, same)| !same)
        .map(|(name, _)| name)
    }
}

/// The code of a refusal of a shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShardCode {
    /// The name of the org is not a DNS label (ruling 4).
    InvalidOrg,
    /// The body of a request is not valid.
    InvalidRequest,
    /// The org is open already, or its boot runs for another request.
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
    /// The org has a listener that a shard cannot serve (ruling 20): a JS listener, or a listener that a Rust package
    /// takes only as a socket of the process.
    ListenerInShard,
    /// The open names no build that the org can serve (ruling 2b).
    PrebuiltRequired,
    /// The build was made from another set or other layers than the org has now (ruling 2b, Task 9): its `build.json`
    /// has no inputs of `ferrobase build --data`, or other ones.
    PrebuiltMismatch,
    /// A file of the org points an egress target at a loopback or private host.
    PrivateTarget,
    /// The supervisor gave a value that an org of a shard cannot use.
    InvalidConfig,
    /// The boot of the org failed for another cause or panicked, or the org or its data directory is quarantined after
    /// a panic (ruling 9 and the Task 5 ruling I3).
    OpenFailed,
    /// The stop of an org did not end in order (ruling 10).
    StopFailed,
    /// The org is not open, or its close runs.
    NotOpen,
    /// A snapshot needs the read-only mode (ruling 15).
    NotReadOnly,
    /// The read-only mode cannot be turned on: the writer stopped, or the hooks did not end in their limit.
    ReadOnlyFailed,
    /// The copy of a snapshot failed.
    SnapshotFailed,
    /// The close of the org started: a request of the org, or a snapshot that the close cancelled.
    Closing,
    /// A request of the HTTP socket that does not name one open org in one `Ferrobase-Org` header (ruling 18).
    Misdirected,
    /// `POST /org/control` names an org that is not open in the shard (plan 9-2, ruling 42).
    UnknownOrg,
    /// `POST /org/control` names an op that is not in `CONTROL_OPS` (plan 9-2, ruling 42): it runs nothing.
    OpNotAllowed,
}

impl ShardCode {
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
            ShardCode::PrebuiltMismatch => "prebuilt_mismatch",
            ShardCode::PrivateTarget => "private_target",
            ShardCode::InvalidConfig => "invalid_config",
            ShardCode::OpenFailed => "open_failed",
            ShardCode::StopFailed => "stop_failed",
            ShardCode::NotOpen => "not_open",
            ShardCode::NotReadOnly => "not_read_only",
            ShardCode::ReadOnlyFailed => "read_only_failed",
            ShardCode::SnapshotFailed => "snapshot_failed",
            ShardCode::Closing => "closing",
            ShardCode::Misdirected => "misdirected",
            ShardCode::UnknownOrg => "unknown_org",
            ShardCode::OpNotAllowed => "op_not_allowed",
        }
    }

    /// The code of a [`StartRefusal`] of `Instance::open`; `open_failed` for a code that a shard does not pass on.
    fn of_refusal(code: &str) -> ShardCode {
        match code {
            "data_dir_locked" => ShardCode::DataDirLocked,
            "shard_level_key" => ShardCode::ShardLevelKey,
            "listener_in_shard" => ShardCode::ListenerInShard,
            "prebuilt_required" => ShardCode::PrebuiltRequired,
            "prebuilt_mismatch" => ShardCode::PrebuiltMismatch,
            "private_target" => ShardCode::PrivateTarget,
            "invalid_config" => ShardCode::InvalidConfig,
            _ => ShardCode::OpenFailed,
        }
    }

    /// The HTTP status of the code on the config socket; `misdirected` is of the HTTP socket (421).
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            ShardCode::InvalidOrg
            | ShardCode::InvalidRequest
            | ShardCode::ShardLevelKey
            | ShardCode::ListenerInShard
            | ShardCode::PrebuiltRequired
            | ShardCode::PrebuiltMismatch
            | ShardCode::PrivateTarget
            | ShardCode::InvalidConfig => 400,
            ShardCode::AlreadyOpen | ShardCode::DataDirLocked | ShardCode::NotReadOnly => 409,
            ShardCode::NotOpen | ShardCode::UnknownOrg => 404,
            ShardCode::OpNotAllowed => 403,
            ShardCode::Misdirected => 421,
            ShardCode::ShardFull | ShardCode::MemoryFull | ShardCode::Stopping | ShardCode::Closing => 503,
            ShardCode::OpenFailed | ShardCode::StopFailed | ShardCode::ReadOnlyFailed | ShardCode::SnapshotFailed => 500,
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

    /// The refusal of an error of `Instance::open`: the code of the first [`StartRefusal`] in its causes, else
    /// `invalid_config` with its message for an `invalid_config` [`ferrobase_auth::AuthError`] (a mistake in the app's
    /// settings that the auth load refuses), else `open_failed`. The text of a cause never gives the code: a text of the
    /// app can start with any word.
    fn of_open(error: &anyhow::Error) -> ShardError {
        let refused_settings = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<ferrobase_auth::AuthError>())
            .filter(|refused| refused.code == "invalid_config");
        if let Some(refused) = refused_settings
            && error.chain().all(|cause| cause.downcast_ref::<StartRefusal>().is_none())
        {
            return ShardError::new(ShardCode::InvalidConfig, refused.message.clone());
        }
        let code = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<StartRefusal>())
            .map_or(ShardCode::OpenFailed, |refusal| ShardCode::of_refusal(refusal.code));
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
    /// The request of the boot: only an equal request joins it.
    request: OpenRequest,
    boot: Boot,
    /// The memory that the open counts, in MiB.
    need_mb: u64,
    /// The data directory, canonical.
    data: PathBuf,
}

/// The table of the orgs of a shard.
#[derive(Default)]
struct Table {
    slots: HashMap<OrgName, OrgSlot>,
    opening: HashMap<OrgName, Opening>,
    /// The orgs whose boot panicked, and their data directories (canonical): a half-started instance can still have a
    /// live writer, so neither opens again in this process (the Task 5 ruling I3).
    quarantined_orgs: HashSet<OrgName>,
    quarantined_data: HashSet<PathBuf>,
    /// The queue of the supervisor events of each org that the shard opened, until a poll takes the last event of an
    /// org that left (ruling 22).
    events: HashMap<OrgName, Arc<events::OrgEvents>>,
    /// True after the stop started: each open is refused with `stopping`.
    stopping: bool,
    /// True after the stop took the slots to close them: a boot that ends later closes its own instance.
    collected: bool,
}

impl Table {
    /// The org of this table whose data directory (canonical) is `data`, holds it or is inside it.
    fn data_holder(&self, data: &Path) -> Option<OrgName> {
        let open = self.slots.iter().map(|(org, slot)| (org, slot.app().data()));
        let opening = self.opening.iter().map(|(org, opening)| (org, opening.data.as_path()));
        open.chain(opening).find(|(_, other)| nested(data, other)).map(|(org, _)| org.clone())
    }
}

/// True when `a` is `b`, is inside `b`, or holds `b` (by components).
fn nested(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// The seams of the tests of a shard. A build without the feature `test-support` has no field.
#[derive(Debug, Clone, Default)]
pub struct ShardSeams {
    /// Each boot logs `org_boot_held` and waits for [`Shard::release_boot_for_tests`].
    #[cfg(feature = "test-support")]
    pub hold_boots: bool,
    /// After each open, the engine of the org counts this many kept runtimes.
    #[cfg(feature = "test-support")]
    pub kept_at_open: usize,
    /// Each boot of the org of this name panics after its line `org_boot`.
    #[cfg(feature = "test-support")]
    pub panic_boot: Option<String>,
    /// Each close of the org of this name panics after its instance closed.
    #[cfg(feature = "test-support")]
    pub panic_close: Option<String>,
    /// Each snapshot waits before its first copy until the close of its org marks it closing
    /// ([`Shard::snapshots_held_for_tests`]).
    #[cfg(feature = "test-support")]
    pub hold_snapshots: bool,
    /// The config socket holds each answer of `/shard/close` until the stop of the shard ended, and a moment more: a
    /// shard that does not wait for its answers then exits before the answer is written.
    #[cfg(feature = "test-support")]
    pub late_close_answer: bool,
}

/// The kept runtimes of one org that the total of the shard has counted. The total only grows: a kept runtime is never
/// freed, also when its org closes or its boot fails (the Task 5 ruling I2).
struct KeptTally {
    counts: Arc<EngineCounts>,
    /// The count of `counts` that the total holds.
    seen: AtomicUsize,
    /// The total of the shard.
    total: Arc<AtomicUsize>,
}

impl KeptTally {
    /// Adds the kept runtimes of the org since the last call to the total of the shard.
    fn flush(&self) {
        let now = self.counts.kept();
        let before = self.seen.fetch_max(now, Ordering::SeqCst);
        self.total.fetch_add(now.saturating_sub(before), Ordering::SeqCst);
    }
}

/// The parts of a shard that its boots and its watchers share.
struct Inner {
    table: Mutex<Table>,
    settings: ShardSettings,
    log_routes: ferrobase_log::LogRoutes,
    /// The kept runtimes of all orgs that this shard ever had (ruling 12).
    kept_total: Arc<AtomicUsize>,
    /// True when `kept_total` passed `shard.maxKeptRuntimes`.
    kept_over: tokio::sync::watch::Sender<bool>,
    /// True when the stop of an org failed or the writer of an org died (ruling 10).
    failed: tokio::sync::watch::Sender<bool>,
    /// True when [`Shard::stop`] ended.
    stopped: tokio::sync::watch::Sender<bool>,
    /// The timer of the drains and of the limits of the shard.
    timer: Arc<dyn ferrobase_sync::time::Timer>,
    /// The one convert service of the shard, from `settings.convert`: each org converts with it, so `convert.workers`
    /// is the count of workers of the process, not of each org. Each instance holds a clone until its close; the
    /// service stops when the last holder drops, after each org closed. It has no task of its own: each call runs on a
    /// task that keeps the span of its caller, so its lines go to the org that converts.
    convert: Arc<ferrobase_convert::service::Convert>,
    #[cfg(feature = "test-support")]
    seams: ShardSeams,
    #[cfg(feature = "test-support")]
    held_boots: tokio::sync::Semaphore,
    /// The count of the boots that waited for their release.
    #[cfg(feature = "test-support")]
    boots_held: tokio::sync::watch::Sender<usize>,
    /// The count of the snapshots that waited ([`ShardSeams::hold_snapshots`]).
    #[cfg(feature = "test-support")]
    snapshots_held: tokio::sync::watch::Sender<usize>,
}

/// The table of the orgs of a shard, its ceilings and its log. Its org table, counters and ceilings are fields of this
/// value: a process can hold more than one shard.
pub struct Shard {
    inner: Arc<Inner>,
}

impl Shard {
    /// A shard with no org, with the ceilings, the org sizes and the convert service of `settings`. Each org gets its
    /// own delivery in `log_routes`, whose dispatch is the global subscriber of the process. `worker` is the command of
    /// a convert worker (`convert_settings::worker_command`, this binary).
    #[must_use]
    pub fn new(settings: ShardSettings, log_routes: ferrobase_log::LogRoutes, worker: WorkerCommand) -> Shard {
        Shard::with_seams(settings, log_routes, worker, ShardSeams::default())
    }

    /// A shard as [`Shard::new`], with the seams of the tests.
    #[must_use]
    pub fn with_seams(settings: ShardSettings, log_routes: ferrobase_log::LogRoutes, worker: WorkerCommand, seams: ShardSeams) -> Shard {
        Shard::with_timer(settings, log_routes, worker, seams, Arc::new(ferrobase_sync::time::SystemTimer))
    }

    /// A shard as [`Shard::with_seams`], whose drains and limits wait on `timer` (a test gives a clock that it moves).
    #[must_use]
    pub fn with_timer(
        settings: ShardSettings,
        log_routes: ferrobase_log::LogRoutes,
        worker: WorkerCommand,
        seams: ShardSeams,
        timer: Arc<dyn ferrobase_sync::time::Timer>,
    ) -> Shard {
        // A build without the feature `test-support` has seams with no field.
        #[cfg(not(feature = "test-support"))]
        let ShardSeams {} = seams;
        // Made outside the span of an org: its one line about Landlock is of the shard.
        let convert = Arc::new(ferrobase_convert::service::Convert::new(settings.convert, worker));
        Shard {
            inner: Arc::new(Inner {
                table: Mutex::new(Table::default()),
                settings,
                log_routes,
                kept_total: Arc::new(AtomicUsize::new(0)),
                kept_over: tokio::sync::watch::Sender::new(false),
                failed: tokio::sync::watch::Sender::new(false),
                stopped: tokio::sync::watch::Sender::new(false),
                timer,
                convert,
                #[cfg(feature = "test-support")]
                seams,
                #[cfg(feature = "test-support")]
                held_boots: tokio::sync::Semaphore::new(0),
                #[cfg(feature = "test-support")]
                boots_held: tokio::sync::watch::Sender::new(0),
                #[cfg(feature = "test-support")]
                snapshots_held: tokio::sync::watch::Sender::new(0),
            }),
        }
    }

    /// Resolves when `count` snapshots have waited ([`ShardSeams::hold_snapshots`]).
    #[cfg(feature = "test-support")]
    pub async fn snapshots_held_for_tests(&self, count: usize) {
        let mut held = self.inner.snapshots_held.subscribe();
        // The sender lives as long as `self`.
        let _ = held.wait_for(|held| *held >= count).await;
    }

    /// Lets one held boot go on ([`ShardSeams::hold_boots`]).
    #[cfg(feature = "test-support")]
    pub fn release_boot_for_tests(&self) {
        self.inner.held_boots.add_permits(1);
    }

    /// Resolves when `count` boots have waited for their release ([`ShardSeams::hold_boots`]).
    #[cfg(feature = "test-support")]
    pub async fn boots_held_for_tests(&self, count: usize) {
        let mut held = self.inner.boots_held.subscribe();
        // The sender lives as long as `self`.
        let _ = held.wait_for(|held| *held >= count).await;
    }

    /// The settings of the shard.
    #[must_use]
    pub fn settings(&self) -> &ShardSettings {
        &self.inner.settings
    }

    /// Opens the org of `request`: the checks of the table, then one boot of an `Instance` with `Supervised`, with the
    /// `set` of the request and the sizes of the shard. A second open of an org whose boot runs awaits the same boot when
    /// its request is equal (ruling 9). The boot runs to its end when the caller goes away.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a data directory that cannot be resolved, or that is the app directory or the build;
    /// `stopping`; `open_failed` for an org or a data directory that a panic quarantined; `already_open` for an open org
    /// or a boot of another request; `data_dir_locked` for a data directory that holds, or is inside, the one of another
    /// org; `shard_full` (`shard.maxOrgs`), `memory_full` (`shard.memoryMb`); a refusal of the open (`data_dir_locked`,
    /// `shard_level_key`, `prebuilt_required`, …); `open_failed` for another failure or a panic of the boot.
    pub async fn open(&self, request: OpenRequest) -> Result<(), ShardError> {
        let org = request.org.clone();
        let opened = self.open_checked(request).await;
        if let Err(error) = &opened {
            tracing::info!(event = "open_refused", %org, code = error.code.as_str(), "an open of the org is refused");
        }
        opened
    }

    /// The open of [`Shard::open`], with no line for its refusal.
    async fn open_checked(&self, request: OpenRequest) -> Result<(), ShardError> {
        let org = request.org.clone();
        let data = canonical(&request.data)?;
        for (name, path) in [("appDir", &request.app_dir), ("prebuilt", &request.prebuilt)] {
            if canonical(path).is_ok_and(|path| nested(&data, &path)) {
                return Err(ShardError::invalid_request(format!(
                    "the data directory {} is the {name} {} of the open, holds it or is inside it",
                    request.data.display(),
                    path.display()
                )));
            }
        }
        let need = need_mb(&self.inner.settings.org, &request.set);
        let boot = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            if table.stopping {
                return Err(ShardError::new(ShardCode::Stopping, "the shard stops: it opens no org"));
            }
            if table.quarantined_orgs.contains(&org) || table.quarantined_data.iter().any(|other| nested(&data, other)) {
                return Err(ShardError::new(
                    ShardCode::OpenFailed,
                    format!(
                        "the org {org} or its data directory is quarantined: an earlier boot panicked in this shard; open it in another shard"
                    ),
                ));
            }
            if table.slots.contains_key(&org) {
                return Err(ShardError::new(ShardCode::AlreadyOpen, format!("the org {org} is open already")));
            }
            if let Some(opening) = table.opening.get(&org) {
                if let Some(field) = opening.request.first_difference(&request) {
                    return Err(ShardError::new(
                        ShardCode::AlreadyOpen,
                        format!("the boot of the org {org} runs for another request: its {field} differs"),
                    ));
                }
                tracing::info!(event = "open_joined", %org, "an open of the org waits for the boot that runs");
                opening.boot.clone()
            } else {
                if let Some(holder) = table.data_holder(&data) {
                    return Err(ShardError::new(
                        ShardCode::DataDirLocked,
                        format!(
                            "the data directory {} is, holds or is inside the data directory of the org {holder}",
                            request.data.display()
                        ),
                    ));
                }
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
                let boot = Inner::start_boot(&self.inner, request.clone(), need, data.clone());
                table.opening.insert(org, Opening { request, boot: boot.clone(), need_mb: need, data });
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

    /// The totals of the orgs and the ceilings of the shard. `keptRuntimes` is the total of the shard, with the orgs that
    /// left.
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
            kept_runtimes: self.inner.kept_total.load(Ordering::SeqCst),
            memory_mb: used_mb(&table),
            stopping: table.stopping,
            ceilings: Ceilings {
                max_orgs: settings.max_orgs,
                max_kept_runtimes: settings.max_kept_runtimes,
                memory_mb: settings.memory_mb,
            },
        }
    }

    /// True when the kept runtimes of all orgs passed `shard.maxKeptRuntimes` (ruling 12).
    #[must_use]
    pub fn kept_is_over(&self) -> bool {
        *self.inner.kept_over.borrow()
    }

    /// Resolves when the kept runtimes of all orgs passed `shard.maxKeptRuntimes` (ruling 12): the shard must then stop
    /// with exit 70.
    pub async fn kept_past_bound(&self) {
        let mut over = self.inner.kept_over.subscribe();
        if over.wait_for(|over| *over).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Resolves when [`Shard::stop`] ended.
    pub(super) async fn stopped(&self) {
        let mut stopped = self.inner.stopped.subscribe();
        if stopped.wait_for(|stopped| *stopped).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// The stop of the shard (ruling 23): each open is refused from now on, and the stop waits for each boot that runs
    /// for up to the default drain (10 s). Then each org closes as `close` does, with the default drain, all in parallel;
    /// a close that runs already is awaited. The sync sockets get 1012 ("service restart"), so that their clients
    /// connect again at once. A boot that ends after the wait closes its own instance. The convert service of the shard
    /// does not stop here: it stops once, at the drop of the shard, after each org closed and dropped its clone.
    ///
    /// # Errors
    ///
    /// `stop_failed` with each org whose stop did not end in order (ruling 10), and when a boot did not end in the wait.
    pub async fn stop(&self) -> Result<(), ShardError> {
        let drain = std::time::Duration::from_millis(protocol::DEFAULT_DRAIN_MS);
        let boots: Vec<Boot> = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.stopping = true;
            table.opening.values().map(|opening| opening.boot.clone()).collect()
        };
        // An org whose boot ends now takes its slot: it closes below with the others. With no boot, no wait starts on the
        // timer. A boot that does not end in the drain closes its own org at its end, which the process may not wait
        // for: the stop is then not in order (exit 70).
        let mut failed = Vec::new();
        if !boots.is_empty() {
            tokio::select! {
                _ = futures_util::future::join_all(boots) => {}
                () = self.inner.timer.sleep(drain) => {
                    tracing::warn!(event = "boots_not_ended", "a boot did not end in the drain of the stop; it closes its own org at its end");
                    failed.push("a boot did not end in the drain of the stop".to_string());
                }
            }
        }
        let closes: Vec<(OrgName, slot::CloseTask)> = {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.collected = true;
            let apps: Vec<Arc<OrgApp>> = table
                .slots
                .values_mut()
                .map(|slot| {
                    let app = Arc::clone(slot.app());
                    *slot = OrgSlot::Closing(Arc::clone(&app));
                    app
                })
                .collect();
            apps.iter().map(|app| (app.name().clone(), Inner::start_close(&self.inner, app, drain))).collect()
        };
        for (org, closed) in futures_util::future::join_all(closes.into_iter().map(|(org, close)| async move { (org, close.await) })).await
        {
            if let Err(error) = closed {
                failed.push(format!("{org}: {error}"));
            }
        }
        self.inner.check_kept();
        self.inner.table.lock().unwrap_or_else(PoisonError::into_inner).slots.clear();
        self.inner.stopped.send_replace(true);
        if failed.is_empty() { Ok(()) } else { Err(ShardError::new(ShardCode::StopFailed, failed.join("; "))) }
    }
}

impl Inner {
    /// Starts the boot of the org of `request` on a task of its own, and gives the future that each open of the org
    /// awaits. The task runs to its end also when no open waits for it any more; a panic of the task fails its opens
    /// with `open_failed` and quarantines the org and its data directory `data` (ruling 9, the Task 5 ruling I3).
    fn start_boot(inner: &Arc<Inner>, request: OpenRequest, need: u64, data: PathBuf) -> Boot {
        let org = request.org.clone();
        // A detached task: the boot is of the org, not of the request that started it. The open enters the `org` span
        // of the org itself.
        let task = ferrobase_log::spawn_detached(Inner::boot(Arc::clone(inner), request, need, data));
        async move {
            match task.await {
                Ok(result) => result,
                Err(error) => {
                    let what = if error.is_panic() { "panicked" } else { "was cancelled" };
                    tracing::error!(event = "org_boot_failed", %org, "the boot of the org {what}; the org and its data directory are quarantined");
                    Err(ShardError::new(ShardCode::OpenFailed, format!("the boot of the org {org} {what}")))
                }
            }
        }
        .boxed()
        .shared()
    }

    /// The boot of one org: the watch of its kept runtimes, the open of its instance, then its slot in the table. Its
    /// entry in `opening` goes at its end, also at a refusal and at a panic.
    async fn boot(inner: Arc<Inner>, request: OpenRequest, need: u64, data: PathBuf) -> Result<(), ShardError> {
        let org = request.org.clone();
        let mut leave = LeaveOpening { inner: &inner, org: Some(org.clone()), data: data.clone() };
        tracing::info!(event = "org_boot", %org, "the boot of an org starts");
        #[cfg(feature = "test-support")]
        if inner.seams.panic_boot.as_deref() == Some(org.as_str()) {
            panic!("the boot of the org {org} panics (--test-panic-boot)");
        }
        #[cfg(feature = "test-support")]
        if inner.seams.hold_boots {
            tracing::info!(event = "org_boot_held", %org, "the boot of the org waits for a line on stdin (--test-hold-boot)");
            inner.boots_held.send_modify(|held| *held += 1);
            if let Ok(permit) = inner.held_boots.acquire().await {
                permit.forget();
            }
        }
        let counts = EngineCounts::new();
        // From the start of the boot: a runtime that a failed boot kept counts too.
        let tally = Arc::new(KeptTally { counts: Arc::clone(&counts), seen: AtomicUsize::new(0), total: Arc::clone(&inner.kept_total) });
        // A worker of the shard: detached, so that its lines are of the shard, not of the org.
        let watcher = ferrobase_log::spawn_detached(Inner::watch_kept(Arc::clone(&inner), Arc::clone(&tally)));
        let Opened { instance, .. } = match inner.open_instance(&request, &data, Arc::clone(&counts)).await {
            Ok(opened) => opened,
            Err(error) => {
                watcher.abort();
                tally.flush();
                inner.check_kept();
                let refusal = ShardError::of_open(&error);
                tracing::warn!(event = "org_open_refused", %org, code = refusal.code.as_str(), "the open of the org failed: {error:#}");
                return Err(refusal);
            }
        };
        let writer_end = instance.writer_end();
        let app = Arc::new(OrgApp::new(org.clone(), data, instance, Arc::clone(&tally), need, now_ms()));
        app.add_watcher(watcher.abort_handle());
        let collected = {
            let mut table = inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            if table.collected {
                true
            } else {
                table.opening.remove(&org);
                table.slots.insert(org.clone(), OrgSlot::Open(Arc::clone(&app)));
                false
            }
        };
        if collected {
            // The stop took the slots before this boot ended: the boot closes its own instance (its entry in `opening`
            // goes at the drop of `leave`).
            app.mark_closing();
            if let Err(error) = app.stop_instance(CLOSE_SERVICE_RESTART).await {
                tracing::error!(event = "org_stop_failed", %org, %error, "the stop of the org did not end in order");
                inner.failed.send_replace(true);
            }
            return Err(ShardError::new(ShardCode::Stopping, "the shard stops: it opens no org"));
        }
        leave.org = None;
        // A worker of the shard: an org whose writer died takes no more writes, so the shard stops as after a failed
        // stop (ruling 10). The close of the org ends the wait too; that end is not a failure.
        let watched = Arc::downgrade(&app);
        let shard = Arc::downgrade(&inner);
        let ender = ferrobase_log::spawn_detached(async move {
            let end = writer_end.await;
            if let Some(app) = watched.upgrade()
                && !app.is_closing()
                && let Some(shard) = shard.upgrade()
            {
                tracing::error!(event = "org_writer_ended", org = %app.name(), %end, "the writer of the org ended; the shard must stop");
                shard.failed.send_replace(true);
            }
        });
        app.add_watcher(ender.abort_handle());
        tracing::info!(event = "org_open", %org, "the org is open");
        #[cfg(feature = "test-support")]
        for _ in 0..inner.seams.kept_at_open {
            app.engine_counts().note_kept_for_tests();
        }
        // The ceiling is judged before the answer of the open.
        tally.flush();
        inner.check_kept();
        Ok(())
    }

    /// Opens the `Instance` of `request` with `Supervised` on `data`, the canonical data directory that the checks of the
    /// open used (a link made after the checks cannot send the boot to another directory): the `set` of the request with
    /// the sizes of the shard above it, the log routes and the convert service of the shard. The one trusted proxy of the org is
    /// [`TRUSTED_PROXY`], in the place of a value of `set` (ruling 18): each request of the HTTP socket comes from
    /// [`HTTP_PEER`], so the auth layer reads the client address from `X-Forwarded-For`.
    async fn open_instance(&self, request: &OpenRequest, data: &Path, counts: Arc<EngineCounts>) -> anyhow::Result<Opened> {
        let mut layers = OrgLayers::new(request.set.clone(), request.env_file.clone()).with_sizes(&self.settings.org);
        layers.set.insert(http::TRUSTED_PROXY_KEY.to_string(), TRUSTED_PROXY.to_string());
        let supervisor = self.events_for(&request.org);
        let spec = InstanceSpec {
            app_dir: &request.app_dir,
            data,
            prebuilt: Some(&request.prebuilt),
            source_maps: false,
            settings: Settings::default(),
            auth: AuthServe::product(),
            engine_counts: counts,
            embedding: Embedding::Supervised {
                org: request.org.as_str().to_string(),
                layers,
                log_routes: self.log_routes.clone(),
                supervisor,
                convert: Arc::clone(&self.convert),
            },
        };
        Instance::open(spec).await
    }

    /// The queue of the supervisor events of `org`, made at its first open; a later open of the org adds to the same
    /// queue (ruling 22).
    fn events_for(&self, org: &OrgName) -> Arc<events::OrgEvents> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(table.events.entry(org.clone()).or_insert_with(|| Arc::new(events::OrgEvents::new(org.clone()))))
    }

    /// The queue of the supervisor events of `org`, if the shard has one.
    fn events_of(&self, org: &OrgName) -> Option<Arc<events::OrgEvents>> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner).events.get(org).cloned()
    }

    /// Drops the queue of `org` when the org is not open or opening and no event waits: a later poll is then `not_open`.
    fn forget_events(&self, org: &OrgName) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let gone = !table.slots.contains_key(org) && !table.opening.contains_key(org);
        if gone && table.events.get(org).is_some_and(|events| events.is_empty()) {
            table.events.remove(org);
        }
    }

    /// Adds each kept runtime of the org of `tally` to the total of the shard as it comes, until the close of the org
    /// (or the failure of its boot) ends the task.
    async fn watch_kept(inner: Arc<Inner>, tally: Arc<KeptTally>) {
        loop {
            let seen = tally.seen.load(Ordering::SeqCst);
            Arc::clone(&tally.counts).kept_above(seen).await;
            tally.flush();
            inner.check_kept();
        }
    }

    /// Marks the shard over its bound when the kept runtimes of all orgs (also the orgs that left) pass
    /// `shard.maxKeptRuntimes` (ruling 12).
    fn check_kept(&self) {
        let kept = self.kept_total.load(Ordering::SeqCst);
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
/// `None`): a boot that fails leaves no entry, so that a later open boots again. At a panic, the org and its data
/// directory are quarantined under the same lock, so that no open starts between the two.
struct LeaveOpening<'a> {
    inner: &'a Inner,
    org: Option<OrgName>,
    /// The data directory, canonical.
    data: PathBuf,
}

impl Drop for LeaveOpening<'_> {
    fn drop(&mut self) {
        if let Some(org) = self.org.take() {
            let mut table = self.inner.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.opening.remove(&org);
            if std::thread::panicking() {
                table.quarantined_data.insert(std::mem::take(&mut self.data));
                table.quarantined_orgs.insert(org);
            }
        }
    }
}

/// The path `path` with each link resolved: its nearest ancestor that exists (or the path itself), resolved, and the
/// parts below it that do not exist yet (a data directory that the open makes, at any depth).
///
/// # Errors
///
/// `invalid_request` when no ancestor can be resolved, or when a missing part is not a plain name (`..`).
fn canonical(path: &Path) -> Result<PathBuf, ShardError> {
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(found) = std::fs::canonicalize(at) {
            return Ok(missing.iter().rev().fold(found, |found, part| found.join(part)));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                at = parent;
            }
            _ => return Err(ShardError::invalid_request(format!("the path {} cannot be resolved", path.display()))),
        }
    }
}

/// The memory that the orgs of `table` count, open and opening, in MiB.
fn used_mb(table: &Table) -> u64 {
    let open = table.slots.values().map(|slot| slot.app().need_mb());
    let opening = table.opening.values().map(|opening| opening.need_mb);
    open.chain(opening).fold(0, u64::saturating_add)
}

/// The memory that an org of the sizes `sizes` and the supervisor settings `set` counts, in MiB: the need of its pool
/// (`memory::pool_need_bytes_at`), one runtime of each write runtime and, on each shared thread, one call place for each
/// idle runtime that the org keeps (at least 1; no more than the thread holds at this size). Each counted runtime has the most
/// loaded size (`shard.org.loadedMemoryMaxMb`; G148). It counts limits, not use (ruling 12).
fn need_mb(sizes: &OrgSizes, set: &BTreeMap<String, String>) -> u64 {
    const MIB: usize = 1024 * 1024;
    let pool = ferrobase_js::PoolSettings {
        write_runtimes: sizes.write_runtimes,
        shared_threads: sizes.shared_threads,
        runtime: ferrobase_js::RuntimeSettings {
            memory_bytes: sizes.runtime_memory_mb.saturating_mul(MIB),
            ..ferrobase_js::RuntimeSettings::default()
        },
        shared_call_memory_bytes: sizes.shared_call_memory_mb.saturating_mul(MIB),
        shared_thread_memory_bytes: sizes.shared_thread_memory_mb.saturating_mul(MIB),
        idle_runtimes: idle_runtimes_of(set),
        ..ferrobase_js::PoolSettings::default()
    };
    let loaded_max = sizes.loaded_memory_max_mb.saturating_mul(MIB);
    crate::memory::pool_need_bytes_at(&pool, loaded_max).div_ceil(1024 * 1024)
}

/// The idle runtimes that an org keeps on each shared thread, as the check of an open can know them:
/// `serverCode.sharedIdleRuntimes` of the supervisor's `set`, else the core's default (`DEFAULT_IDLE_RUNTIMES`). The
/// effective settings of the org are not reachable here: the files of the org (its `.env`, its `ferrobase.toml`) are read
/// in the boot, after this check. The router always gives the key in `set` (a ceiling, pinned to the default), and
/// `set` is above the files of the org, so with the router the value of `set` is the effective one. A value that is not
/// a number counts as the default; the boot refuses it.
fn idle_runtimes_of(set: &BTreeMap<String, String>) -> usize {
    set.get("serverCode.sharedIdleRuntimes")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(crate::server_code_settings::DEFAULT_IDLE_RUNTIMES)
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
    /// The supervisor of `--supervisor-gid` and `--supervisor-uid`, if any (plan 9-2, ruling 42).
    pub supervisor: Option<Supervisor>,
    /// The seams of the tests.
    pub seams: ShardSeams,
}

/// A supervisor that runs as another user than the shard (plan 9-2, ruling 42): `--supervisor-gid` and
/// `--supervisor-uid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Supervisor {
    /// The group of the socket directory and of the three sockets.
    pub gid: u32,
    /// The uid that the config socket takes in addition to the uid of the shard.
    pub uid: u32,
}

impl Supervisor {
    /// The supervisor of the flags `--supervisor-gid` (`gid`) and `--supervisor-uid` (`uid`): both or neither.
    ///
    /// # Errors
    ///
    /// One flag alone, or a value of 0; the message names the flag.
    pub fn from_flags(gid: Option<u32>, uid: Option<u32>) -> anyhow::Result<Option<Supervisor>> {
        let (gid, uid) = match (gid, uid) {
            (None, None) => return Ok(None),
            (Some(_), None) => bail!("--supervisor-gid is given without --supervisor-uid: give both or neither"),
            (None, Some(_)) => bail!("--supervisor-uid is given without --supervisor-gid: give both or neither"),
            (Some(gid), Some(uid)) => (gid, uid),
        };
        // Root is never the supervisor of a shard: the group 0 and the uid 0 would open the sockets to root by name.
        if gid == 0 {
            bail!("--supervisor-gid is 0: the supervisor group must not be the group of root");
        }
        if uid == 0 {
            bail!("--supervisor-uid is 0: the supervisor must not be root");
        }
        Ok(Some(Supervisor { gid, uid }))
    }
}

/// True when a peer with the uid `peer` may use the config socket of a shard that runs as `own` with `supervisor`: the
/// uid of the shard, or the uid of the supervisor. With no supervisor only the uid of the shard passes (plan 9-2, ruling
/// 42). Root has no place of its own here.
#[must_use]
pub fn supervisor_peer_ok(peer: u32, own: u32, supervisor: Option<Supervisor>) -> bool {
    peer == own || supervisor.is_some_and(|supervisor| supervisor.uid == peer)
}

/// The command `ferrobase shard`: the settings of the shard, the check of the directory of each socket (ruling 5), the
/// bind of the three sockets, the ready line on stdout (ruling 6), then the service until SIGTERM or SIGINT, or until the
/// kept runtimes pass their bound. `log_routes` is the global subscriber of the process. Gives the exit code: 0 after a
/// stop in order; 70 after a stop that failed, or when the kept runtimes passed their bound.
///
/// # Errors
///
/// A value of `--set` that is not a key `shard.*` or not valid; a socket path that is not absolute, that names the path
/// of another socket, or that names a file that is not a socket; `socket_in_use` for a socket that answers; a socket
/// directory that does not exist, is a link or not a directory, belongs to another user, has a mode other than 0700 (0710
/// and the supervisor group with a [`Supervisor`]), or changes during the bind; a socket that cannot be bound or whose
/// group cannot be set; a ready line that cannot be written. The sockets that were bound are removed.
pub async fn run(args: ShardArgs, log_routes: ferrobase_log::LogRoutes) -> anyhow::Result<u8> {
    let settings = shard_settings_of(&args.set)?;
    // The Sentry of the shard itself (ruling 16), from its own process environment and `--set` (ruling 7). The lines
    // with no org go there; each org has its own client from its env file.
    let (log, dsn) = shard_log_of(&args.set, &crate::ferrobase_environment()?)?;
    let process = log_routes.process().clone();
    crate::log_service::bind_process_sentry(&process, dsn, &log);
    let code = serve_shard(args, settings, log_routes).await;
    // The close of the client sends each event that waits, within its own deadline. Off the async worker.
    let closed = ferrobase_log::spawn_blocking(move || process.set_sentry(None)).await;
    if closed.is_err() {
        tracing::warn!(event = "shard_sentry_close_failed", "the close of the Sentry client of the shard did not end");
    }
    code
}

/// The part of [`run`] after its settings: the sockets, the ready line and the service.
async fn serve_shard(args: ShardArgs, settings: ShardSettings, log_routes: ferrobase_log::LogRoutes) -> anyhow::Result<u8> {
    let paths = [args.config_socket.clone(), args.http_socket.clone(), args.listen_socket.clone()];
    let euid = nix::unistd::geteuid().as_raw();
    let mut dirs = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        if paths[..index].contains(path) {
            bail!("the socket path {} is given for two sockets", path.display());
        }
        dirs.push(check_socket_dir(path, euid, args.supervisor)?);
    }
    // Before a socket is bound: a shard that cannot start a convert worker does not start.
    let worker = crate::convert_settings::worker_command()?;
    // Before the ready line: a SIGTERM after it always reaches the stop.
    let stop = crate::stop_signal().context("the shard cannot catch SIGTERM and SIGINT")?;
    let mut bound = BoundSockets(Vec::new());
    let config_listener = bind_socket(&args.config_socket, &dirs[0], args.supervisor, &mut bound)?;
    let http_listener = bind_socket(&args.http_socket, &dirs[1], args.supervisor, &mut bound)?;
    let listen_listener = bind_socket(&args.listen_socket, &dirs[2], args.supervisor, &mut bound)?;
    let config_listener = config::PeerChecked::new(config_listener, euid, args.supervisor);
    #[cfg(feature = "test-support")]
    let hold_boots = args.seams.hold_boots;
    let shard = Arc::new(Shard::with_seams(settings, log_routes, worker, args.seams));
    #[cfg(feature = "test-support")]
    if hold_boots {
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
    let config_router =
        ferrobase_tls::linger::lingering(config::router(shard.clone())).into_make_service_with_connect_info::<config::ConfigPeer>();
    // With a graceful shutdown: the end of the task then tells that each answer of the socket went out.
    let (stop_config, config_stops) = tokio::sync::oneshot::channel::<()>();
    let serving = axum::serve(config_listener, config_router).with_graceful_shutdown(async move {
        let _ = config_stops.await;
    });
    let config = ferrobase_log::spawn_detached(serving.into_future());
    let http = ferrobase_log::spawn_detached(http::serve(http_listener, Arc::clone(&shard), euid, args.supervisor));
    let listen = ferrobase_log::spawn_detached(listen::serve(listen_listener, Arc::clone(&shard), euid, args.supervisor));
    let ready = protocol::Ready {
        event: protocol::READY_EVENT.to_string(),
        config_socket: args.config_socket.clone(),
        http_socket: args.http_socket.clone(),
        listen_socket: args.listen_socket.clone(),
    };
    let printed = serde_json::to_string(&ready).map_err(anyhow::Error::new).and_then(|line| {
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{line}")?;
        stdout.flush()?;
        Ok(())
    });
    if let Err(error) = printed {
        for task in [config.abort_handle(), http.abort_handle(), listen.abort_handle()] {
            task.abort();
        }
        return Err(error.context("the ready line cannot be written"));
    }
    tracing::info!(event = "shard_ready", "the shard is ready");
    tokio::select! {
        signal = stop => tracing::info!(event = "shard_stop", %signal, "the shard stops"),
        () = shard.kept_past_bound() => {}
        () = shard.failed() => tracing::error!(event = "shard_stop", "the stop of an org failed or its writer died; the shard stops (ruling 10)"),
    }
    // The shard stops accepting on its three sockets, and their files go. A connection of the config socket ends after
    // the answer of its request that runs: an open that runs gets `stopping`, and an idle connection closes. A
    // connection of the HTTP socket that is open already is not cut (each one has its own task): its requests in flight
    // end in the drain of the stop, and a new request gets 503 `closing`, then 421 when its org has closed.
    let _ = stop_config.send(());
    for task in [http.abort_handle(), listen.abort_handle()] {
        task.abort();
    }
    drop(bound);
    let stopped = shard.stop().await;
    if let Err(error) = &stopped {
        tracing::error!(event = "shard_stop_failed", %error, "the stop of the shard did not end in order");
    }
    // Ruling 10: each answer of the config socket (the `stop_failed` of the close that stops the shard) goes out before
    // the process ends. A client that does not take its answer holds the exit for this bound only.
    tokio::select! {
        _ = config => {}
        () = shard.inner.timer.sleep(std::time::Duration::from_millis(protocol::DEFAULT_DRAIN_MS)) => {
            tracing::warn!(event = "shard_answers_cut", "a connection of the config socket did not end; the shard exits");
        }
    }
    Ok(if shard.kept_is_over() || shard.has_failed() || stopped.is_err() { EXIT_STOP_FAILED } else { 0 })
}

/// The keys of the Sentry of the shard itself that `--set` and the process environment give (ruling 16). The DSN is a
/// secret: only the process environment gives it (`FERROBASE_LOG_SENTRY_DSN`), as for `serve`.
const SHARD_LOG_KEYS: [&str; 2] = ["log.sentry.environment", "log.sentry.sampleRate"];

/// The settings of the shard from its `--set` values: each key must be a key `shard.*`, a key `convert.*` (the one
/// convert service of the shard) or a key of [`SHARD_LOG_KEYS`]. The settings of an org come in its open, never from
/// the command line or the environment of the shard.
fn shard_settings_of(set: &[(String, String)]) -> anyhow::Result<ShardSettings> {
    if set.iter().any(|(key, _)| key == crate::log_service::DSN_KEY) {
        bail!(
            "--set {}: the DSN is a secret; give it in the environment variable {} of the shard",
            crate::log_service::DSN_KEY,
            ferrobase_config::Registry::env_name(crate::log_service::DSN_KEY)
        );
    }
    if let Some((key, _)) = set
        .iter()
        .find(|(key, _)| !key.starts_with("shard.") && !crate::convert_settings::is_key(key) && !SHARD_LOG_KEYS.contains(&key.as_str()))
    {
        bail!(
            "--set {key}: the shard takes only the keys shard.*, convert.*, log.sentry.environment and log.sentry.sampleRate; the supervisor gives each setting of an org in its open"
        );
    }
    let registry = crate::serve_settings::registry()?;
    let shard_keys = set.iter().filter(|(key, _)| key.starts_with("shard.") || crate::convert_settings::is_key(key)).cloned().collect();
    let layers = ferrobase_config::Layers { set_flags: shard_keys, ..ferrobase_config::Layers::default() };
    ShardSettings::resolve(&layers, &registry)
}

/// The settings of the Sentry of the shard itself (ruling 16) and its DSN: the keys of [`SHARD_LOG_KEYS`] from `--set`
/// (`set`), then from the process environment (`env`); the DSN from `env` only. An empty DSN is no DSN. No other value
/// of the environment is read here: each other key of the log is of an org.
///
/// # Errors
///
/// A value that the rules of the log refuse; the message names the key and its source, never the value.
fn shard_log_of(
    set: &[(String, String)],
    env: &BTreeMap<String, String>,
) -> anyhow::Result<(crate::log_settings::LogSettings, Option<zeroize::Zeroizing<String>>)> {
    let names: Vec<String> = SHARD_LOG_KEYS.iter().map(|key| ferrobase_config::Registry::env_name(key)).collect();
    let process = env.iter().filter(|(name, _)| names.contains(name)).map(|(name, value)| (name.clone(), value.clone())).collect();
    let layers = ferrobase_config::Layers {
        set_flags: set.iter().filter(|(key, _)| SHARD_LOG_KEYS.contains(&key.as_str())).cloned().collect(),
        env: ferrobase_config::EnvValues::new(process, BTreeMap::new()),
        ..ferrobase_config::Layers::default()
    };
    let registry = crate::serve_settings::registry()?;
    let log = crate::log_settings::LogSettings::resolve(&layers, &registry)?;
    let dsn = env
        .get(&ferrobase_config::Registry::env_name(crate::log_service::DSN_KEY))
        .filter(|dsn| !dsn.is_empty())
        .map(|dsn| zeroize::Zeroizing::new(dsn.clone()));
    Ok((log, dsn))
}

/// The directory of a socket as the check found it: its path, its device, its inode, and the directory itself, open.
struct SocketDir {
    path: PathBuf,
    dev: u64,
    ino: u64,
    /// The directory that the check read: the group of each socket is set through it.
    opened: std::fs::File,
}

/// Checks a socket path (ruling 5): it is absolute, and its directory exists, is a directory and not a link (it is opened
/// with `O_DIRECTORY | O_NOFOLLOW` and read with `fstat`), belongs to the user `euid` and has the mode 0700, so that no
/// other user can reach the socket. With a `supervisor` (plan 9-2, ruling 42) the directory has the mode 0710 and the
/// group of the supervisor: the supervisor can reach a socket by its name, and can list no file.
///
/// # Errors
///
/// Each check that fails, with the path.
fn check_socket_dir(path: &Path, euid: u32, supervisor: Option<Supervisor>) -> anyhow::Result<SocketDir> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    if !path.is_absolute() {
        bail!("the socket path {} is not absolute", path.display());
    }
    let Some(dir) = path.parent() else { bail!("the socket path {} has no directory", path.display()) };
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(dir)
        .with_context(|| format!("the socket directory {} cannot be read as a directory that is not a link", dir.display()))?;
    let meta = opened.metadata().with_context(|| format!("the socket directory {} cannot be read", dir.display()))?;
    if !meta.is_dir() {
        bail!("the socket directory {} is not a directory", dir.display());
    }
    if meta.uid() != euid {
        bail!("the socket directory {} belongs to the user {}, not to the user of the shard ({euid})", dir.display(), meta.uid());
    }
    let mode = meta.mode() & 0o777;
    let wanted = if supervisor.is_some() { 0o710 } else { 0o700 };
    if mode != wanted {
        bail!("the socket directory {} has the mode {mode:04o}; it must have the mode {wanted:04o}", dir.display());
    }
    if let Some(supervisor) = supervisor
        && meta.gid() != supervisor.gid
    {
        bail!(
            "the socket directory {} belongs to the group {}, not to the supervisor group ({})",
            dir.display(),
            meta.gid(),
            supervisor.gid
        );
    }
    Ok(SocketDir { path: dir.to_path_buf(), dev: meta.dev(), ino: meta.ino(), opened })
}

/// The socket files that a start bound: each goes at the drop (the stop, or a start that fails after a bind).
struct BoundSockets(Vec<PathBuf>);

impl Drop for BoundSockets {
    fn drop(&mut self) {
        for path in &self.0 {
            if let Err(error) = std::fs::remove_file(path) {
                tracing::warn!(path = %path.display(), %error, "the socket file cannot be removed");
            }
        }
    }
}

/// Binds a Unix socket at `path` in the checked directory `dir`, with the mode 0600, and adds it to `bound`. With a
/// `supervisor` (plan 9-2, ruling 42), the socket then gets the group of the supervisor (set through the open directory,
/// with no link followed) and the mode 0660. A socket file of an earlier process at the path is removed when a connect
/// to it fails; a socket that answers belongs to a process that runs. After the bind, the directory must still be the
/// one that the check found.
///
/// # Errors
///
/// A file at the path that is not a socket; `socket_in_use` for a socket that answers; a bind, a change of the group or
/// a change of the mode that fails; a directory that another one replaced during the bind.
fn bind_socket(
    path: &Path,
    dir: &SocketDir,
    supervisor: Option<Supervisor>,
    bound: &mut BoundSockets,
) -> anyhow::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                bail!("socket_in_use: the socket {} answers: another process serves it", path.display());
            }
            std::fs::remove_file(path).with_context(|| format!("the old socket {} cannot be removed", path.display()))?;
        }
        Ok(_) => bail!("the socket path {} names a file that is not a socket", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(anyhow::Error::new(error).context(format!("the socket path {} cannot be read", path.display()))),
    }
    let listener = tokio::net::UnixListener::bind(path).with_context(|| format!("the socket {} cannot be bound", path.display()))?;
    bound.0.push(path.to_path_buf());
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("the mode of the socket {} cannot be set", path.display()))?;
    if let Some(supervisor) = supervisor {
        let Some(name) = path.file_name() else { bail!("the socket path {} has no file name", path.display()) };
        nix::unistd::fchownat(
            &dir.opened,
            name,
            None,
            Some(nix::unistd::Gid::from_raw(supervisor.gid)),
            nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .with_context(|| {
            format!("the group of the socket {} cannot be set to the supervisor group ({})", path.display(), supervisor.gid)
        })?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))
            .with_context(|| format!("the mode of the socket {} cannot be set", path.display()))?;
    }
    let now =
        std::fs::symlink_metadata(&dir.path).with_context(|| format!("the socket directory {} cannot be read", dir.path.display()))?;
    if now.dev() != dir.dev || now.ino() != dir.ino {
        bail!("the socket directory {} changed during the bind of {}", dir.path.display(), path.display());
    }
    Ok(listener)
}

/// The uid of the peer of `stream`, a connection of a socket of the shard, when it is the uid `own` of the shard or the
/// uid of `supervisor` ([`supervisor_peer_ok`]). Else `None` and one `warn` line with the event `event` and the uid (or
/// the error of the read of the uid), and the caller drops the stream with no byte read or written.
fn peer_ok(stream: &tokio::net::UnixStream, event: &'static str, own: u32, supervisor: Option<Supervisor>) -> Option<u32> {
    match stream.peer_cred() {
        Ok(peer) if supervisor_peer_ok(peer.uid(), own, supervisor) => Some(peer.uid()),
        Ok(peer) => {
            tracing::warn!(event, uid = peer.uid(), "a connection of a socket of the shard from another uid is closed");
            None
        }
        Err(error) => {
            tracing::warn!(event, %error, "the uid of a connection of a socket of the shard cannot be read; the connection is closed");
            None
        }
    }
}

/// The accept loop of the socket `socket`: `serve` takes each connection.
async fn accept_each(socket: &'static str, listener: tokio::net::UnixListener, mut serve: impl FnMut(tokio::net::UnixStream)) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => serve(stream),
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

    /// An error of the open gives the code of its `StartRefusal`; an error whose text only starts with a code is
    /// `open_failed`.
    #[test]
    fn the_code_of_an_open_error() {
        let locked = anyhow::Error::new(StartRefusal::new("data_dir_locked", "the data directory is in use")).context("the start failed");
        assert_eq!(ShardError::of_open(&locked).code, ShardCode::DataDirLocked);
        let text = anyhow::anyhow!("data_dir_locked: a text of the app");
        assert_eq!(ShardError::of_open(&text).code, ShardCode::OpenFailed);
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

    /// The shard command takes the keys `convert.*` of its one convert service; the twin: a key of an org is refused.
    #[test]
    fn the_shard_command_takes_the_convert_keys() {
        let set = |key: &str, value: &str| vec![(key.to_string(), value.to_string())];
        let settings = shard_settings_of(&set("convert.workers", "3")).unwrap();
        assert_eq!(settings.convert.workers, 3);
        assert_eq!(shard_settings_of(&[]).unwrap().convert, ferrobase_convert::service::ConvertSettings::default());
        assert!(shard_settings_of(&set("convert.workers", "0")).is_err(), "a value out of its range");
        let refused = shard_settings_of(&set("convert.bogus", "1")).unwrap_err().to_string();
        assert!(refused.contains("takes only the keys shard.*, convert.*"), "{refused}");
    }

    /// Ruling 12 and g105: the need of an org of the default sizes: 2 write runtimes of 64 MiB, and on its one shared
    /// thread one call place for each idle runtime that it keeps, at most the memory of the thread, and at least one
    /// place. Each runtime also counts the growth cap, a quarter of its call memory (G125), and the most loaded size of a
    /// runtime, 60 MiB (G148): 140 and 80 MiB. A loaded size below the most one gives smaller places, so the count does
    /// not stop at the places of this size. The kept count is `serverCode.sharedIdleRuntimes` of the supervisor's `set`
    /// (the router pins 2), else the core's default 2.
    #[test]
    fn the_need_of_an_org_counts_its_idle_runtimes() {
        let set = |value: &str| BTreeMap::from([("serverCode.sharedIdleRuntimes".to_string(), value.to_string())]);
        let sizes = OrgSizes::default();
        // The 80 MiB thread is one place of 80 MiB.
        assert_eq!(need_mb(&sizes, &BTreeMap::new()), 2 * 140 + 80, "no value in set: the core's default of 2");
        assert_eq!(need_mb(&sizes, &set("9")), 2 * 140 + 80, "no more than the one place of the thread");
        // A thread of 320 MiB holds 4 places.
        let wide = OrgSizes { shared_thread_memory_mb: 320, ..OrgSizes::default() };
        assert_eq!(need_mb(&wide, &BTreeMap::new()), 2 * 140 + 2 * 80, "no value in set: the core's default of 2");
        assert_eq!(need_mb(&wide, &set("2")), 2 * 140 + 2 * 80, "the router's pin");
        assert_eq!(need_mb(&wide, &set("0")), 2 * 140 + 80, "no idle runtime: still the place of one call");
        assert_eq!(need_mb(&wide, &set("3")), 2 * 140 + 3 * 80);
        assert_eq!(need_mb(&wide, &set("9")), 2 * 140 + 4 * 80, "no more than the 4 places of the thread");
        assert_eq!(need_mb(&wide, &set("x")), 2 * 140 + 2 * 80, "a value that is not a number (the boot refuses it): the default");
        // Runtimes of 8 MiB have places of 28 MiB, so a thread of 150 MiB keeps all 4.
        let low = OrgSizes { shared_thread_memory_mb: 150, ..OrgSizes::default() };
        assert_eq!(need_mb(&low, &set("4")), 2 * 140 + 150, "4 idle runtimes of a size below the most one");
        let part = OrgSizes { shared_thread_memory_mb: 200, ..OrgSizes::default() };
        assert_eq!(need_mb(&part, &set("9")), 2 * 140 + 200, "at most the memory of the thread");
        let smaller = OrgSizes { loaded_memory_max_mb: 20, ..OrgSizes::default() };
        assert_eq!(need_mb(&smaller, &set("2")), 2 * 100 + 2 * 40, "a smaller most loaded size counts less");
        // A place of 40 MiB above a thread of 16 MiB (a start refuses it): the thread and one load, 36 MiB.
        let small = OrgSizes { shared_thread_memory_mb: 16, loaded_memory_max_mb: 20, ..sizes };
        assert_eq!(need_mb(&small, &set("2")), 2 * 100 + 36, "at most the thread and one load in progress");
    }

    /// The Task 5 ruling I2: the total only grows, and a flush that comes late adds nothing twice.
    #[cfg(feature = "test-support")]
    #[test]
    fn the_kept_total_only_grows() {
        let total = Arc::new(AtomicUsize::new(0));
        let counts = EngineCounts::new();
        let tally = KeptTally { counts: Arc::clone(&counts), seen: AtomicUsize::new(0), total: Arc::clone(&total) };
        counts.note_kept_for_tests();
        tally.flush();
        tally.flush();
        assert_eq!(total.load(Ordering::SeqCst), 1);
        drop(tally);
        let other = EngineCounts::new();
        let tally = KeptTally { counts: Arc::clone(&other), seen: AtomicUsize::new(0), total: Arc::clone(&total) };
        other.note_kept_for_tests();
        tally.flush();
        assert_eq!(total.load(Ordering::SeqCst), 2, "the runtimes of an org that left stay counted");
    }

    /// G2 of the re-review: a missing path resolves through its nearest ancestor that exists, at any depth; a missing
    /// `..` is refused.
    #[test]
    fn a_missing_path_resolves_through_its_nearest_ancestor() {
        let root = ferrobase_testlog::private_tempdir();
        let real = std::fs::canonicalize(root.path()).unwrap();
        assert_eq!(canonical(&root.path().join("a/b/c")), Ok(real.join("a/b/c")));
        assert_eq!(canonical(root.path()), Ok(real.clone()));
        assert_eq!(canonical(&root.path().join("a/..")).map_err(|error| error.code), Err(ShardCode::InvalidRequest));
    }

    /// Minor 2 of the review: a data directory that is, holds or is inside another is nested; a sibling is not.
    #[test]
    fn nested_data_directories() {
        assert!(nested(Path::new("/d/a"), Path::new("/d/a")));
        assert!(nested(Path::new("/d/a/b"), Path::new("/d/a")));
        assert!(nested(Path::new("/d"), Path::new("/d/a")));
        assert!(!nested(Path::new("/d/a"), Path::new("/d/ab")));
        assert!(!nested(Path::new("/d/a"), Path::new("/d/b")));
    }
}
