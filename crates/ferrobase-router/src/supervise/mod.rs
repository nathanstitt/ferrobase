//! The shard processes on the router's side (plan 9-2, rulings 16-19, 26, 41, 45-47): the uid slots, the start of a
//! shard through [`Privileged`], its ready line, its log lines, its crash and back-off, and the stop of all shards.
//!
//! Each spawn, signal, change of owner and cgroup write goes through [`Privileged`], so the logic is the same in
//! `Direct` and in `Helper` mode; this module never starts a process or sends a signal itself. The reap of leftover
//! shards is no step of this module: the router's start calls `Privileged::reap` after the lock of the root (ruling 46).
mod child;
pub mod client;
pub mod logs;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::Timer;
use sha2::{Digest as _, Sha256};
use tokio::sync::{Notify, broadcast, watch};

pub use self::client::{ControlAnswer, ShardClient, ShardRefusal};
use crate::{
    binaries::BinaryHash,
    cgroup::Limits,
    forms::Hidden,
    helper::checks::CGROUP_CONTROLLERS,
    privileged::{ChildId, PrivError, Privileged},
    settings::{RouterSettings, ShardsSettings},
    uids::{Slot, Slots},
};

/// The longest wait for the ready line of a shard, on the router's timer (ruling 16).
pub const READY_WAIT: Duration = Duration::from_secs(30);

/// The time between the SIGTERM and the SIGKILL of a stop of the router (ruling 19).
pub const STOP_GRACE: Duration = crate::child::KILL_AFTER;

/// The first back-off after a crash of a shard key (ruling 18); it doubles for each crash of the key in
/// [`CRASH_WINDOW`], up to [`BACK_OFF_MOST`].
pub const BACK_OFF_FIRST: Duration = Duration::from_secs(1);

/// The longest back-off after crashes.
pub const BACK_OFF_MOST: Duration = Duration::from_secs(60);

/// The window in which the crashes of one shard key count for its back-off.
pub const CRASH_WINDOW: Duration = Duration::from_secs(600);

/// The time that a slot rests after the root helper called it `busy`: the longest wait of the helper for what an
/// exited child left, after which a quarantined slot is checked each second (Task 3b).
pub const BUSY_REST: Duration = crate::child::CLEAR_BOUND;

/// The most shards of one key: the number of a shard name has 1 to 6 digits.
pub const MAX_NUMBER: u32 = 999_999;

/// The open descriptors that one permitted connection can need: the client, the shard and one more (checklist 42).
pub const FILES_PER_CONNECTION: u64 = 3;

/// The key of a shard (ruling 8): the canonical path of the app directory and the SHA-256 of the `ferrobase` binary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShardKey {
    /// The canonical path of the app directory.
    pub app: PathBuf,
    /// The SHA-256 of the `ferrobase` binary.
    pub binary: [u8; 32],
}

impl ShardKey {
    /// The 12 lower hex characters of the name of a shard of this key: the start of the SHA-256 of the app path, a
    /// zero byte, and the hash of the binary.
    #[must_use]
    pub fn hex12(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.app.as_os_str().as_encoded_bytes());
        hasher.update([0u8]);
        hasher.update(self.binary);
        hasher.finalize().iter().take(6).map(|byte| format!("{byte:02x}")).collect()
    }
}

/// The end of a shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardExit {
    /// The shard name.
    pub name: String,
    /// Its key.
    pub key: ShardKey,
    /// Its generation.
    pub generation: u64,
    /// Its exit code.
    pub code: Option<i32>,
    /// The signal that ended it.
    pub signal: Option<i32>,
    /// True when the shard ended by itself (any code), not after a stop of the router: a crash (ruling 18).
    pub crashed: bool,
    /// True when the connection of the child ended with no exit (the loss of the root helper, ruling 40): the slot
    /// stays taken and the directories stay with the slot's uid.
    pub lost: bool,
    /// The back-off of the key after a crash: no shard of the key starts before it passed.
    pub back_off: Option<Duration>,
}

/// A started shard (ruling 47): the uid is the slot's. After [`ShardHandle::ended`] ends, do not use the handle or a
/// [`ShardClient`] of it again: the slot and the socket paths can go to a new shard.
#[derive(Debug, Clone)]
pub struct ShardHandle {
    /// The shard name: `shard-<12 hex of the key>-<n>`.
    pub name: String,
    /// Its key.
    pub key: ShardKey,
    /// Its generation: the directory of its sockets.
    pub generation: u64,
    /// The config socket.
    pub config: PathBuf,
    /// The HTTP socket.
    pub http: PathBuf,
    /// The listener socket.
    pub listen: PathBuf,
    /// The pid.
    pub pid: u32,
    /// The child id for [`Privileged::signal`].
    pub child: ChildId,
    /// The slot of the range (`Helper` mode).
    pub slot: Option<Slot>,
    /// `shard.maxOrgs`.
    pub cap: usize,
    ended: watch::Receiver<Option<ShardExit>>,
}

impl ShardHandle {
    /// The client of the config socket, with the time limits on `timer`.
    #[must_use]
    pub fn client(&self, timer: Arc<dyn Timer>) -> ShardClient {
        ShardClient::new(self.config.clone(), timer)
    }

    /// True when the exit of the shard came (then [`ShardHandle::ended`] is ready).
    #[must_use]
    pub fn has_ended(&self) -> bool {
        self.ended.borrow().is_some() || self.ended.has_changed().is_err()
    }

    /// The exit of the shard when it came. A watch whose sender went with no exit gives a lost exit, as
    /// [`ShardHandle::ended`] does.
    #[must_use]
    pub fn exit(&self) -> Option<ShardExit> {
        if let Some(exit) = self.ended.borrow().clone() {
            return Some(exit);
        }
        self.ended.has_changed().is_err().then(|| self.lost_exit())
    }

    /// The exit of a shard whose watch ended with no exit.
    fn lost_exit(&self) -> ShardExit {
        ShardExit {
            name: self.name.clone(),
            key: self.key.clone(),
            generation: self.generation,
            code: None,
            signal: None,
            crashed: true,
            lost: true,
            back_off: None,
        }
    }

    /// Ends at the exit of the shard (checklist 6): a caller that waits for an answer of the shard waits for this too.
    pub async fn ended(&self) -> ShardExit {
        let mut ended = self.ended.clone();
        let seen = ended.wait_for(Option::is_some).await.ok().and_then(|exit| exit.clone());
        seen.unwrap_or_else(|| self.lost_exit())
    }
}

/// An error of the start of a shard, or of the start of [`Shards`].
#[derive(Debug, thiserror::Error)]
pub enum SuperviseError {
    /// `shards.max` shards run.
    #[error("{0} shards run, the most that shards.max permits")]
    Full(usize),
    /// Each slot of the uid range is taken or rests.
    #[error("no slot of the uid range is free")]
    NoSlot,
    /// Each number of a shard name of this key is in use.
    #[error("each number of a shard name of this key is in use")]
    NoName,
    /// The key backs off after a crash (ruling 18).
    #[error("the shards of this key back off after a crash; the next start is in {retry_after:?}")]
    BackOff {
        /// The time to the end of the back-off.
        retry_after: Duration,
    },
    /// A directory or the pid file of the shard cannot be made.
    #[error("the shard {name}: cannot make {path}: {source}")]
    Dirs {
        /// The shard name.
        name: String,
        /// The path.
        path: PathBuf,
        /// The error of the system.
        source: std::io::Error,
    },
    /// A privileged step (a change of owner, the spawn) failed.
    #[error("the shard {name}: {source}")]
    Privileged {
        /// The shard name.
        name: String,
        /// The error of the step.
        source: PrivError,
    },
    /// The ready line is not valid, or names other socket paths than the router gave: the shard is killed.
    #[error("the shard {name} wrote a ready line that does not name its three socket paths; it is killed")]
    BadReady {
        /// The shard name.
        name: String,
    },
    /// No ready line came in [`READY_WAIT`]: the shard is killed.
    #[error("the shard {name} wrote no ready line in {READY_WAIT:?}; it is killed")]
    NoReady {
        /// The shard name.
        name: String,
    },
    /// The shard ended before its ready line.
    #[error("the shard {} ended before its ready line (code {:?}, signal {:?}: {})", .0.name, .0.code, .0.signal, logs::meaning(.0.code))]
    Ended(Box<ShardExit>),
    /// A start error of [`Shards`]: the settings of the cgroups or the length of the socket paths.
    #[error("{0}")]
    Settings(String),
    /// [`Shards::stop_all`] ran: no shard starts after it, and a start that was in flight is stopped.
    #[error("the router stops its shards; no shard starts")]
    Stopping,
    /// The shard of a handle ended, ends now, or is stopping: no directory goes to its slot.
    #[error("the shard {0} ended or stops; nothing goes to its slot")]
    Gone(String),
}

/// The longest path of a Unix socket, in bytes, with no NUL (`sun_path` is 104 bytes on macOS and 108 on Linux).
#[cfg(target_os = "macos")]
pub const MAX_SOCKET_PATH: usize = 103;

/// The longest path of a Unix socket, in bytes, with no NUL (`sun_path` is 104 bytes on macOS and 108 on Linux).
#[cfg(not(target_os = "macos"))]
pub const MAX_SOCKET_PATH: usize = 107;

/// The longest socket path of a shard below `root` (checklist C16): `<root>/run/<the longest shard name>/<the longest
/// generation>/listen.sock`.
#[must_use]
pub fn longest_socket_path(root: &Path) -> usize {
    let name = format!("shard-{}-{MAX_NUMBER}", "0".repeat(12));
    let path = root.join("run").join(name).join(u64::MAX.to_string()).join("listen.sock");
    path.as_os_str().len()
}

/// Checks that each socket path of a shard below `root` fits [`MAX_SOCKET_PATH`].
///
/// # Errors
///
/// [`SuperviseError::Settings`] when the root is too long.
pub fn check_socket_paths(root: &Path) -> Result<(), SuperviseError> {
    let longest = longest_socket_path(root);
    if longest > MAX_SOCKET_PATH {
        return Err(SuperviseError::Settings(format!(
            "the root {} is too long: a socket path of a shard can have {longest} bytes, and this system permits {MAX_SOCKET_PATH}",
            root.display()
        )));
    }
    Ok(())
}

/// A live shard of the table.
#[derive(Debug)]
struct Live {
    key: ShardKey,
    generation: u64,
    slot: Option<Slot>,
    /// The child, after the spawn.
    child: Option<ChildId>,
    /// The [`Privileged::epoch`] of the spawn.
    epoch: u64,
    /// True after the router asked it to stop: its exit is no crash.
    stopping: bool,
    /// True from the start of the end steps of the shard (its exit came): its slot can be free before its entry goes,
    /// so no directory may go to the slot any more (checklist 8).
    ending: bool,
    /// The exit, for each [`ShardHandle::ended`].
    ended: watch::Sender<Option<ShardExit>>,
}

/// The table of the shards.
#[derive(Debug)]
struct State {
    slots: Option<Slots>,
    live: BTreeMap<String, Live>,
    next_generation: u64,
    crashes: HashMap<ShardKey, Vec<i64>>,
    backing_off: HashMap<ShardKey, i64>,
    /// True after [`Shards::stop_all`] began: a start is refused.
    closed: bool,
    /// True after the grace of [`Shards::stop_all`]: a start in flight kills its child after the spawn.
    killing: bool,
    /// The shards that ended with no exit (the loss of the root helper, ruling 40): their directories and their slots
    /// wait for [`Shards::recover_lost`].
    lost: Vec<LostShard>,
    /// The [`Privileged::epoch`] of the last [`Shards::recover_lost`]: a loss of an older epoch that comes after it
    /// has no recovery to wait for, so its end steps run at once.
    recovered_epoch: u64,
}

/// A shard that ended with no exit.
#[derive(Debug, Clone)]
struct LostShard {
    name: String,
    generation: u64,
    slot: Option<Slot>,
}

/// A test seam: the next start waits before its gives until the test opens it.
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub(crate) struct Gate {
    reached: tokio::sync::oneshot::Sender<()>,
    open: tokio::sync::oneshot::Receiver<()>,
}

/// What the shards share.
struct Inner {
    privileged: Arc<Privileged>,
    timer: Arc<dyn Timer>,
    root: PathBuf,
    helper_mode: bool,
    set: BTreeMap<String, String>,
    shard_memory_mb: Option<u64>,
    limits: Option<Limits>,
    max: usize,
    sentry_dsn: Option<Hidden>,
    state: Mutex<State>,
    exits: broadcast::Sender<ShardExit>,
    emptied: Notify,
    /// Each form that a start sent (a test seam).
    #[cfg(feature = "test-support")]
    sent: Mutex<Vec<crate::forms::SpawnForm>>,
    /// The gate of the next start (a test seam).
    #[cfg(feature = "test-support")]
    gate: Mutex<Option<Gate>>,
    /// True after `stop_all` set `killing` (a test seam).
    #[cfg(feature = "test-support")]
    killing_set: watch::Sender<bool>,
    /// The hook that each start calls after a good ready line (a test seam): a test binds a `FakeShard` there.
    #[cfg(feature = "test-support")]
    on_ready: Mutex<Option<ReadyHook>>,
    /// When set, the end steps of a shard that ended with no exit wait for one permit first (a test seam of I2).
    #[cfg(feature = "test-support")]
    lost_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

/// The hook of [`Shards::on_ready`] (a test seam).
#[cfg(feature = "test-support")]
pub type ReadyHook = Arc<dyn Fn(&ShardHandle) + Send + Sync>;

/// The shard processes of one router.
#[derive(Clone)]
pub struct Shards {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Shards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shards").field("root", &self.inner.root).field("helper_mode", &self.inner.helper_mode).finish_non_exhaustive()
    }
}

/// The lock of the table: a panic of another holder does not stop the router.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// True, with one `warn`, when the soft limit `soft` of open descriptors is lower than [`FILES_PER_CONNECTION`] for each
/// connection that the settings permit (checklist 42): the connections of the front (`router.http.maxConnections`) and
/// the pooled connections to the shards (`shards.max` × `shards.poolPerShard`). The math saturates.
#[must_use]
pub fn check_nofile(soft: u64, settings: &RouterSettings) -> bool {
    let shards = &settings.shards;
    let pooled = shards.max.saturating_mul(shards.pool_per_shard);
    let connections = u64::try_from(settings.http_max_connections.saturating_add(pooled)).unwrap_or(u64::MAX);
    let need = connections.saturating_mul(FILES_PER_CONNECTION);
    let low = soft < need;
    if low {
        tracing::warn!(soft, need, connections, "nofile_low: RLIMIT_NOFILE is lower than 3 open files for each permitted connection");
    }
    low
}

/// The soft limit of open descriptors of the process.
fn soft_nofile() -> Option<u64> {
    match nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE) {
        Ok((soft, _)) => Some(soft),
        Err(error) => {
            tracing::warn!(error = %error, "cannot read RLIMIT_NOFILE");
            None
        }
    }
}

/// The limits of the cgroup of each shard (ruling 17), or `None` with one `warn` when no `shards.cgroupRoot` is set. In
/// `Direct` mode the router writes the cgroup files itself, so it checks `cgroup.subtree_control` of the root here (in
/// `Helper` mode the helper checks it at its start).
fn cgroup_limits(shards: &ShardsSettings, helper_mode: bool) -> Result<Option<Limits>, SuperviseError> {
    let Some(root) = &shards.cgroup_root else {
        tracing::warn!(
            "cgroups_off: shards.cgroupRoot is not set, so the shards run with no cgroup and no hard memory bound (set it on a Linux production host)"
        );
        return Ok(None);
    };
    let (Some(memory_mb), Some(pids), Some(cpu)) = (shards.memory_mb, shards.pids, shards.cpu) else {
        return Err(SuperviseError::Settings("shards.cgroupRoot needs shards.memoryMb, shards.pids and shards.cpu".to_string()));
    };
    if !helper_mode {
        let control = root.join("cgroup.subtree_control");
        let text = std::fs::read_to_string(&control)
            .map_err(|error| SuperviseError::Settings(format!("shards.cgroupRoot: cannot read {}: {error}", control.display())))?;
        let words: Vec<&str> = text.split_whitespace().collect();
        if let Some(missing) = CGROUP_CONTROLLERS.iter().find(|wanted| !words.contains(wanted)) {
            return Err(SuperviseError::Settings(format!(
                "shards.cgroupRoot: {} does not hold {missing} (it must hold memory pids cpu)",
                control.display()
            )));
        }
    }
    Ok(Some(Limits { memory_mb, pids, cpu }))
}

impl Shards {
    /// The shards of the router of `settings`, with the privileged steps of `privileged` and the waits on `timer`. The
    /// start checks: a `shards.cgroupRoot` needs its three limits, and in `Direct` mode a `cgroup.subtree_control` with
    /// `memory pids cpu`; no `shards.cgroupRoot` gives one `warn`; a low `RLIMIT_NOFILE` gives one `warn`.
    ///
    /// # Errors
    ///
    /// [`SuperviseError::Settings`].
    pub fn new(settings: &RouterSettings, privileged: Arc<Privileged>, timer: Arc<dyn Timer>) -> Result<Shards, SuperviseError> {
        let helper_mode = matches!(*privileged, Privileged::Helper(_));
        check_socket_paths(&settings.root)?;
        let limits = cgroup_limits(&settings.shards, helper_mode)?;
        if settings.shards.cap_derived {
            tracing::info!(
                cap = settings.shards.cap,
                shard_memory_mb = settings.shards.shard_memory_mb(),
                org_memory_mb = settings.shards.org_memory_mb(),
                "shards_cap_derived: shards.cap is not set, so the cap is the largest that fits the memory and the pids of a shard"
            );
        }
        if let Some(soft) = soft_nofile() {
            let _ = check_nofile(soft, settings);
        }
        let slots = helper_mode.then(|| Slots::new(settings.shards.uid_range.unwrap_or(0)));
        let next_generation = u64::try_from(timer.now_ms()).unwrap_or(0).max(1);
        let state = State {
            slots,
            live: BTreeMap::new(),
            next_generation,
            crashes: HashMap::new(),
            backing_off: HashMap::new(),
            closed: false,
            killing: false,
            lost: Vec::new(),
            recovered_epoch: 0,
        };
        let inner = Inner {
            privileged,
            timer,
            root: settings.root.clone(),
            helper_mode,
            set: settings.shards.set.clone(),
            shard_memory_mb: settings.shards.memory_mb.map(|_| settings.shards.shard_memory_mb()),
            limits,
            max: settings.shards.max,
            sentry_dsn: settings.shard_sentry_dsn.as_ref().map(|dsn| Hidden(dsn.expose().to_string())),
            state: Mutex::new(state),
            exits: broadcast::channel(64).0,
            emptied: Notify::new(),
            #[cfg(feature = "test-support")]
            sent: Mutex::new(Vec::new()),
            #[cfg(feature = "test-support")]
            gate: Mutex::new(None),
            #[cfg(feature = "test-support")]
            killing_set: watch::channel(false).0,
            #[cfg(feature = "test-support")]
            on_ready: Mutex::new(None),
            #[cfg(feature = "test-support")]
            lost_gate: Mutex::new(None),
        };
        Ok(Shards { inner: Arc::new(inner) })
    }

    /// The exits of the shards, each once.
    #[must_use]
    pub fn exited(&self) -> broadcast::Receiver<ShardExit> {
        self.inner.exits.subscribe()
    }

    /// The count of live shards (also those that start or end).
    #[must_use]
    pub fn live(&self) -> usize {
        lock(&self.inner.state).live.len()
    }

    /// The names of the shards in the table.
    #[must_use]
    pub fn live_names(&self) -> BTreeSet<String> {
        lock(&self.inner.state).live.keys().cloned().collect()
    }

    /// The forms that the starts sent, in order (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn sent_forms(&self) -> Vec<crate::forms::SpawnForm> {
        self.inner.sent.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// True after [`Shards::stop_all`] passed its grace and listed the shards to kill (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn killing_set(&self) -> watch::Receiver<bool> {
        self.inner.killing_set.subscribe()
    }

    /// Sets the hook that each later start calls after a good ready line, before it gives the handle (a test seam): a
    /// test binds a `FakeShard` on the socket paths of the handle there.
    #[cfg(feature = "test-support")]
    pub fn on_ready(&self, hook: ReadyHook) {
        *self.inner.on_ready.lock().unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Holds the next start before its gives (a test seam): the first receiver ends when the start waits there, and a
    /// send (or a drop) of the sender lets it go on.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_next_start(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (reached, reached_rx) = tokio::sync::oneshot::channel();
        let (open_tx, open) = tokio::sync::oneshot::channel();
        *self.inner.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Gate { reached, open });
        (reached_rx, open_tx)
    }

    /// Starts a shard of `key` with `shard.maxOrgs` = `cap` and waits for its ready line (ruling 16).
    ///
    /// # Errors
    ///
    /// A [`SuperviseError`]: a full table or uid range, a back-off, a failed step, or a bad or missing ready line (the
    /// shard is then killed).
    pub async fn start(&self, key: &ShardKey, cap: usize) -> Result<ShardHandle, SuperviseError> {
        child::start(&self.inner, key, cap, None).await
    }

    /// [`Shards::start`] of the binary `file` of `bin/` (plan 9-3, ruling 29); `None` is the `ferrobase` binary.
    ///
    /// # Errors
    ///
    /// As [`Shards::start`]; a binary that fails its check at the spawn is `bad_path`.
    pub async fn start_with(&self, key: &ShardKey, cap: usize, file: Option<BinaryHash>) -> Result<ShardHandle, SuperviseError> {
        child::start(&self.inner, key, cap, file).await
    }

    /// Stops the shard of `handle` with SIGTERM: its end gives its directories back and frees its slot. A shard of
    /// another generation, or one that ended, is left as it is.
    pub async fn stop(&self, handle: &ShardHandle) {
        let child = {
            let mut state = lock(&self.inner.state);
            state.live.get_mut(&handle.name).filter(|live| live.generation == handle.generation).and_then(|live| {
                live.stopping = true;
                live.child
            })
        };
        let Some(child) = child else { return };
        if let Err(error) = self.inner.privileged.signal(child, crate::child::Sig::Term).await {
            tracing::info!(shard = %handle.name, error = %error, "the SIGTERM of a stop did not go out: the shard ended");
            return;
        }
        // A shard that ignores SIGTERM must not keep its slot (fix round 2, I-1): as `stop_all` does, SIGKILL (with
        // `cgroup.kill`) after `KILL_AFTER` on the timer, unless it ended first.
        let (inner, handle) = (Arc::clone(&self.inner), handle.clone());
        let wait = inner.timer.sleep(crate::child::KILL_AFTER);
        ferrobase_spawn::spawn(async move {
            tokio::select! {
                _ = handle.ended() => return,
                () = wait => {}
            }
            let live = lock(&inner.state)
                .live
                .get(&handle.name)
                .is_some_and(|live| live.generation == handle.generation && live.child == Some(child));
            if !live || handle.has_ended() {
                return;
            }
            tracing::warn!(shard = %handle.name, "a stopped shard lives after the kill time; it gets SIGKILL");
            if let Err(error) = inner.privileged.signal(child, crate::child::Sig::Kill).await {
                tracing::info!(shard = %handle.name, error = %error, "the SIGKILL of a stop did not go out: the shard ended");
            }
        });
    }

    /// Stops each shard (ruling 19): SIGTERM through [`Privileged::signal`], then SIGKILL to each shard that lives after
    /// `grace` on the timer (with `cgroup.kill` when it has a cgroup); it ends when each shard ended and its
    /// directories went back. After it began, a start is refused ([`SuperviseError::Stopping`]); a start that was in
    /// flight sends its own signal after its spawn (SIGTERM, or SIGKILL after the grace) and fails.
    pub async fn stop_all(&self, grace: Duration) {
        let children: Vec<(String, ChildId)> = {
            let mut state = lock(&self.inner.state);
            state.closed = true;
            state
                .live
                .iter_mut()
                .filter_map(|(name, live)| {
                    live.stopping = true;
                    live.child.map(|child| (name.clone(), child))
                })
                .collect()
        };
        for (name, child) in &children {
            if let Err(error) = self.inner.privileged.signal(*child, crate::child::Sig::Term).await {
                tracing::info!(shard = %name, error = %error, "the SIGTERM of a stop did not go out: the shard ended");
            }
        }
        let wait = self.inner.timer.sleep(grace);
        tokio::select! {
            () = self.emptied() => return,
            () = wait => {}
        }
        let left: Vec<(String, ChildId)> = {
            let mut state = lock(&self.inner.state);
            state.killing = true;
            #[cfg(feature = "test-support")]
            self.inner.killing_set.send_replace(true);
            state.live.iter().filter_map(|(name, live)| live.child.map(|child| (name.clone(), child))).collect()
        };
        for (name, child) in &left {
            tracing::warn!(shard = %name, "a shard lives after the grace of the stop; it gets SIGKILL");
            if let Err(error) = self.inner.privileged.signal(*child, crate::child::Sig::Kill).await {
                tracing::info!(shard = %name, error = %error, "the SIGKILL of a stop did not go out: the shard ended");
            }
        }
        self.emptied().await;
    }

    /// Ends when the table has no shard.
    async fn emptied(&self) {
        loop {
            let notified = self.inner.emptied.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if lock(&self.inner.state).live.is_empty() {
                return;
            }
            notified.await;
        }
    }

    /// The end steps of each shard that ended with no exit (ruling 40), after a new `Hello` of the root helper: its
    /// directories go back to the router's uid and are deleted, and its slot is free. A step that fails has its line
    /// and keeps the slot taken, as at the end of a shard with an exit.
    pub async fn recover_lost(&self) {
        let lost = {
            let mut state = lock(&self.inner.state);
            // Under the same lock as the end steps of a lost shard: each loss is in this list, or it sees the epoch.
            state.recovered_epoch = self.inner.privileged.epoch();
            std::mem::take(&mut state.lost)
        };
        for shard in &lost {
            tracing::info!(shard = %shard.name, "the directories of a shard that the lost root helper ran go back");
            child::recover(&self.inner, shard).await;
        }
    }

    /// Sets the lost gate (a test seam of I2): the end steps of each shard that ends with no exit wait for one permit
    /// of `gate` before they read the table.
    #[cfg(feature = "test-support")]
    pub fn hold_lost_finish(&self, gate: Arc<tokio::sync::Semaphore>) {
        *self.inner.lost_gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(gate);
    }

    /// The state of the slot `slot` (a test seam): `None` when it is free, else whether its child runs and the count of
    /// directories that it holds.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn slot_hold(&self, slot: Slot) -> Option<(bool, u32)> {
        lock(&self.inner.state).slots.as_ref().and_then(|slots| slots.hold(slot))
    }

    /// Takes a free uid slot for a build or a package job (ruling 26: the jobs and the shards share the one range):
    /// `Ok(None)` in `Direct` mode, where each child runs with the router's uid.
    ///
    /// # Errors
    ///
    /// [`SuperviseError::NoSlot`] when each slot is taken or rests.
    pub fn take_job_slot(&self) -> Result<Option<Slot>, SuperviseError> {
        let now = self.inner.timer.now_ms();
        match lock(&self.inner.state).slots.as_mut() {
            Some(slots) => slots.take(now).map(Some).ok_or(SuperviseError::NoSlot),
            None => Ok(None),
        }
    }

    /// Records that a directory goes to the slot of the shard `handle` ([`Slots::lend`]): call it before the give. Under
    /// the lock of the table it checks that the shard of `handle` (its name and its generation) still runs and does not
    /// stop or end; so a directory never goes to a slot that is free, or that a newer shard took (checklist 8).
    ///
    /// # Errors
    ///
    /// [`SuperviseError::Gone`]: nothing was lent, and the directory must not be given.
    pub fn lend_slot(&self, handle: &ShardHandle) -> Result<(), SuperviseError> {
        let mut guard = lock(&self.inner.state);
        let state = &mut *guard;
        let running =
            state.live.get(&handle.name).is_some_and(|live| live.generation == handle.generation && !live.stopping && !live.ending);
        if !running || handle.has_ended() {
            return Err(SuperviseError::Gone(handle.name.clone()));
        }
        if let (Some(slot), Some(slots)) = (handle.slot, state.slots.as_mut()) {
            slots.lend(slot);
        }
        Ok(())
    }

    /// Records that a directory goes to the job slot `slot` ([`Slots::lend`]): call it before the give.
    pub fn lend_job_slot(&self, slot: Slot) {
        if let Some(slots) = lock(&self.inner.state).slots.as_mut() {
            slots.lend(slot);
        }
    }

    /// Records that the directory of the job slot `slot` came back to the router's uid ([`Slots::returned`]).
    pub fn job_slot_returned(&self, slot: Slot) {
        if let Some(slots) = lock(&self.inner.state).slots.as_mut() {
            slots.returned(slot);
        }
    }

    /// Records that the job of the slot `slot` ended or never started ([`Slots::ended`]).
    pub fn job_slot_ended(&self, slot: Slot) {
        if let Some(slots) = lock(&self.inner.state).slots.as_mut() {
            slots.ended(slot);
        }
    }

    /// The root helper called the job slot `slot` busy: it rests for [`BUSY_REST`] ([`Slots::rest`]).
    pub fn rest_job_slot(&self, slot: Slot) {
        let until = self.inner.timer.now_ms().saturating_add(i64::try_from(BUSY_REST.as_millis()).unwrap_or(i64::MAX));
        if let Some(slots) = lock(&self.inner.state).slots.as_mut() {
            slots.rest(slot, until);
        }
    }
}

/// The three socket paths of a generation directory.
fn socket_paths(run: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (run.join("config.sock"), run.join("http.sock"), run.join("listen.sock"))
}
