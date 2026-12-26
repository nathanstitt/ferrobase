//! The one interface of the privileged steps of the router (plan 9-2, rulings 26, 36, 37, 40, 41 and 46):
//! [`Privileged::Direct`] runs each step in the router with its own uid (no `shards.uidBase`, or a system that is not
//! Linux); [`Privileged::Helper`] sends each step to the root helper over `<root>/helper/helper.sock`. The logic of the
//! router is the same in both modes.
use std::{
    fmt, io,
    os::{fd::OwnedFd, unix::fs::MetadataExt as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrobase_sync::time::{SystemTimer, Timer};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::{
    net::UnixStream,
    sync::{Mutex, broadcast, mpsc, oneshot},
};

use crate::{
    binaries::BinaryHash,
    build_key::{BuildName, SealedBuild},
    cgroup::CgroupRoot,
    child::{ChildExit, Sig},
    engine::Engine,
    forms::{Layout, SpawnForm},
    helper::{
        HELPER_SOCKET,
        checks::{HelloFields, hello_mismatch, router_peer_ok},
        wire::{self, Answer, MAX_HELPER_FRAME, MAX_ROUTER_FRAME, Request},
    },
    lines::ChildLine,
    settings::{PrivMode, RouterSettings},
    uids::{GivePlan, GiveTarget, Owner, UidMap},
};

/// The fixed code of a refused request (ruling 38).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// A frame that does not parse, an unknown op or field, or a wrong type: the connection closes.
    Refused,
    /// A bad name, key, value, spec, grant, env name or limit.
    BadName,
    /// A slot outside the range, or no slot in `Helper` mode.
    BadUid,
    /// A link, another owner, a hard-linked file or a special file on the way or below the target.
    BadPath,
    /// A child id that this session does not hold, or a session that does not live.
    NotOwned,
    /// A slot of a live child, or a second session.
    Busy,
    /// A frame, a rate or a count over its limit.
    Limit,
    /// An error of the system.
    Io,
}

impl Code {
    /// The code as text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Refused => "refused",
            Code::BadName => "bad_name",
            Code::BadUid => "bad_uid",
            Code::BadPath => "bad_path",
            Code::NotOwned => "not_owned",
            Code::Busy => "busy",
            Code::Limit => "limit",
            Code::Io => "io",
        }
    }
}

/// The cause of an `io` refusal: the fixed name of the step that failed and the error number of the system (root-run
/// fix: a failure as root must explain itself). It holds no path and no value (checklist 67), so it can go to the router
/// and into its logs. A helper that sends no cause gives an empty step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IoCause {
    /// The fixed name of the step.
    pub step: String,
    /// The error number of the system, when the step had one.
    pub errno: Option<i32>,
}

impl fmt::Display for IoCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("io")?;
        if !self.step.is_empty() {
            write!(f, ": the step {} failed", self.step)?;
        }
        if let Some(errno) = self.errno {
            write!(f, ": {}", std::io::Error::from_raw_os_error(errno))?;
        }
        Ok(())
    }
}

/// An error of a privileged step. No variant holds a value of `set`, of the env or of a line.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivError {
    /// A refusal with its fixed code (never `io`: that is [`PrivError::Io`]).
    #[error("{}", .0.as_str())]
    Code(Code),
    /// An error of the system: the code `io`, with its cause.
    #[error("{0}")]
    Io(IoCause),
    /// The helper is not reachable, closed the connection, or sent a frame that is not valid.
    #[error("the root helper: {0}")]
    Lost(String),
    /// `<root>/helper/` is not a directory of root (not a link) (ruling 36).
    #[error("{0}: it must be a directory of root that is not a link")]
    HelperDir(PathBuf),
    /// The peer of `helper.sock` is not root (ruling 36).
    #[error("the peer of helper.sock has the uid {0}, not 0")]
    PeerNotRoot(u32),
    /// The `Hello` of the helper names another value of one of the six fields (ruling 37).
    #[error("the root helper has another {0} than the router")]
    HelloMismatch(&'static str),
}

impl PrivError {
    /// An `io` error of the step `step` with the error number of `error` (never its text, which may name a path).
    #[must_use]
    pub fn io(step: &'static str, error: &io::Error) -> PrivError {
        PrivError::Io(IoCause { step: step.to_string(), errno: error.raw_os_error() })
    }

    /// An `io` error of the step `step` that has no error of the system.
    #[must_use]
    pub fn io_step(step: &'static str) -> PrivError {
        PrivError::Io(IoCause { step: step.to_string(), errno: None })
    }

    /// The fixed code of a refusal (`io` for [`PrivError::Io`]); `None` for an error of the connection or the hello.
    #[must_use]
    pub fn code(&self) -> Option<Code> {
        match self {
            PrivError::Code(code) => Some(*code),
            PrivError::Io(_) => Some(Code::Io),
            _ => None,
        }
    }
}

/// The id of a child that a [`Privileged`] gave: a number of its session, never a pid (ruling 38), with the
/// [`Privileged::epoch`] of that session. A helper that starts again gives ids and sessions from 1 again, so the id
/// alone can name a child of a new session; [`Privileged::signal`] sends nothing for an id of another epoch (A9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChildId {
    /// The [`Privileged::epoch`] of the session that started the child (0 in `Direct` mode).
    pub epoch: u64,
    /// The number that the session gave the child.
    pub id: u64,
}

/// A started child (ruling 41): its id, its pid, its lines and its end, in both modes. A drop of the handle stops the
/// child (SIGTERM, then SIGKILL after 15 s).
#[derive(Debug)]
pub struct ChildHandle {
    /// The id for [`Privileged::signal`].
    pub id: ChildId,
    /// The pid (for the pid file of a shard, ruling 45).
    pub pid: u32,
    /// The lines of its output, the first stdout line first.
    pub lines: mpsc::Receiver<ChildLine>,
    /// Its end. In `Helper` mode a connection that ends with no `Exited` drops the sender (ruling 40).
    pub exit: oneshot::Receiver<ChildExit>,
    /// The [`Privileged::epoch`] of its start.
    pub epoch: u64,
}

/// The privileged steps of the router.
#[derive(Debug)]
pub enum Privileged {
    /// The router does each step itself, with its own uid.
    Direct(Direct),
    /// The root helper does each step.
    Helper(HelperClient),
}

/// The lower hex SHA-256 of the file `path`.
///
/// # Errors
///
/// The error of the read.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(buffer.get(..read).unwrap_or_default());
    }
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Opens the root `root` by descriptors from `/`, with no follow of a link at any component
/// ([`crate::fsat::open_dir_path`]): a link in the path gives an error that names it. Each later step uses this
/// descriptor, not the path.
///
/// # Errors
///
/// `InvalidInput` for a link in the path; the error of the system.
pub fn open_root(root: &Path) -> io::Result<OwnedFd> {
    crate::fsat::open_dir_path(root)
}

impl Privileged {
    /// The value of `mode` (ruling 50): `Direct` over the root of `settings`, or a connection to the helper whose
    /// `Hello` must name the values of `settings` and the router's own uid and gid.
    ///
    /// # Errors
    ///
    /// A [`PrivError`] of the start: the root cannot be opened, the helper does not answer, its peer is not root, or
    /// its `Hello` differs.
    pub async fn start(mode: PrivMode, settings: &RouterSettings, timer: Arc<dyn Timer>) -> Result<Privileged, PrivError> {
        match mode {
            PrivMode::Direct => Direct::new(settings, timer).map(Privileged::Direct),
            PrivMode::Helper => {
                let binary_sha256 = sha256_file(&settings.ferrobase_bin)
                    .map_err(|error| PrivError::Lost(format!("cannot read {}: {error}", settings.ferrobase_bin.display())))?;
                let want = HelloFields {
                    uid_base: settings.shards.uid_base.unwrap_or_default(),
                    uid_range: settings.shards.uid_range.unwrap_or_default(),
                    router_uid: nix::unistd::geteuid().as_raw(),
                    router_gid: nix::unistd::getegid().as_raw(),
                    binary_sha256,
                    cgroup_root: settings.shards.cgroup_root.as_ref().map(|path| path.to_string_lossy().into_owned()),
                };
                HelperClient::connect(&settings.root, &want).await.map(|client| Privileged::Helper(client.with_timer(timer)))
            }
        }
    }

    /// Gives `target` to `to` (ruling 27).
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn give(&self, target: GiveTarget, to: Owner) -> Result<GivePlan, PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.give(target, Owner::Router).await,
            Privileged::Helper(client) => match client.request(Request::Give { target, to }).await? {
                Answer::Given { plan } => Ok(plan),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// Starts the child of `form` (ruling 38).
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn spawn(&self, form: SpawnForm) -> Result<ChildHandle, PrivError> {
        match self {
            Privileged::Direct(direct) => direct.spawn(&form).await,
            Privileged::Helper(client) => client.spawn(form).await,
        }
    }

    /// Sends `sig` to the process group of `child`; `Kill` also writes `cgroup.kill` (ruling 38).
    ///
    /// # Errors
    ///
    /// `not_owned` for a child that this session did not start or that exited, and for a child of an older session
    /// (another epoch), to which nothing goes.
    pub async fn signal(&self, child: ChildId, sig: Sig) -> Result<(), PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.signal(0, child.id, sig).await,
            Privileged::Helper(client) => match client.request_in(Request::Signal { child: child.id, sig }, Some(child.epoch)).await? {
                Answer::Done {} => Ok(()),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// Makes `builds/tmp-<n>/` of the slot `slot` (ruling 28).
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn make_build_dir(&self, n: u32, slot: u32) -> Result<(), PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.make_build_dir(n, slot).await,
            Privileged::Helper(client) => match client.request(Request::MakeBuildDir { n, slot }).await? {
                Answer::Done {} => Ok(()),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// Seals the output `builds/tmp-<n>/out/` (rulings 10 and 28); a tree whose files hold more than `max_mb` MiB is `limit`.
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn seal_build(&self, n: u32, max_mb: u64) -> Result<SealedBuild, PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.seal_build(n, max_mb).await,
            Privileged::Helper(client) => match client.request(Request::SealBuild { n, max_mb }).await? {
                Answer::Sealed { key, build_id, inputs } => Ok(SealedBuild { key, build_id, inputs }),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// Deletes `builds/<name>/` (ruling 28).
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn delete_build(&self, name: BuildName) -> Result<(), PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.delete_build(name).await,
            Privileged::Helper(client) => match client.request(Request::DeleteBuild { name }).await? {
                Answer::Done {} => Ok(()),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// The names of `builds/` (ruling 28).
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn list_builds(&self) -> Result<Vec<BuildName>, PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.list_builds().await,
            Privileged::Helper(client) => match client.request(Request::ListBuilds {}).await? {
                Answer::Builds { names } => Ok(names),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// The binaries of `bin/` that pass their checks (plan 9-3, ruling 32): at most 64. The helper reads `bin/` as
    /// root; `Direct` mode reads it with the same checks, with the router's uid as the owner.
    ///
    /// # Errors
    ///
    /// A [`PrivError`].
    pub async fn list_binaries(&self) -> Result<Vec<BinaryHash>, PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.list_binaries().await,
            Privileged::Helper(client) => match client.request(Request::ListBinaries {}).await? {
                Answer::Binaries { names } => Ok(names),
                other => Err(unexpected(&other)),
            },
        }
    }

    /// The reap of leftover shards (rulings 19 and 46) and, in `Direct` mode, of leftover jobs (R-9-2): `Direct` runs it;
    /// `Helper` gives the `reaped` pids of the last `Hello` (the helper ran it before that answer, and it ends its jobs
    /// itself when the router dies, ruling 40). The start runs it before the resume, so before any restore.
    ///
    /// # Errors
    ///
    /// None in this part; the type leaves room for a later error.
    pub async fn reap(&self) -> Result<Vec<u32>, PrivError> {
        match self {
            Privileged::Direct(direct) => {
                let mut reaped = direct.engine.reap().await;
                let (root, stats) = (Arc::clone(&direct.engine.root), direct.engine.read_stats());
                match ferrobase_spawn::spawn_blocking(move || crate::jobs::reap(&root, stats.as_deref())).await {
                    Ok(jobs) => {
                        crate::reap::wait_gone(&jobs).await;
                        reaped.extend(jobs.into_iter().map(|one| one.pid));
                    }
                    Err(error) => tracing::warn!(error = %error, "the reap of leftover jobs stopped"),
                }
                Ok(reaped)
            }
            Privileged::Helper(client) => Ok(client.reaped()),
        }
    }

    /// True from the loss of the root helper to its next `Hello` (ruling 40); never in `Direct` mode.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        match self {
            Privileged::Direct(_) => false,
            Privileged::Helper(client) => client.is_lost(),
        }
    }

    /// The mark of the loss of the root helper ([`HelperClient::lost`]); `None` in `Direct` mode, which has no helper.
    #[must_use]
    pub fn lost(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        match self {
            Privileged::Direct(_) => None,
            Privileged::Helper(client) => Some(client.lost()),
        }
    }

    /// The count of the `Hello`s of the root helper that the router got ([`HelperClient::epoch`]); 0 in `Direct` mode.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        match self {
            Privileged::Direct(_) => 0,
            Privileged::Helper(client) => client.epoch(),
        }
    }

    /// Connects to the root helper again after its loss ([`HelperClient::reconnect`]); in `Direct` mode, nothing.
    ///
    /// # Errors
    ///
    /// A [`PrivError`] of the connect or of the `Hello`.
    pub async fn reconnect(&self) -> Result<Vec<u32>, PrivError> {
        match self {
            Privileged::Direct(_) => Ok(Vec::new()),
            Privileged::Helper(client) => client.reconnect().await,
        }
    }
}

/// The longest wait of a step of a reconnect to the root helper on the client's timer: the end of the old control
/// connection, and the answer of the new `Hello`.
pub const HELPER_WAIT: Duration = Duration::from_secs(30);

/// The error of an answer of another kind than the request needs.
fn unexpected(answer: &Answer) -> PrivError {
    match answer {
        Answer::Error { code: Code::Io, cause } => PrivError::Io(cause.clone().unwrap_or_default()),
        Answer::Error { code, .. } => PrivError::Code(*code),
        other => PrivError::Lost(format!("an answer of another kind: {}", other.name())),
    }
}

/// `Direct` mode: the router does each step itself, with its own uid as each owner.
pub struct Direct {
    engine: Engine,
}

impl std::fmt::Debug for Direct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Direct").field("root", &self.engine.root_path).finish_non_exhaustive()
    }
}

impl Direct {
    /// `Direct` mode over the root and the cgroup root of `settings`.
    ///
    /// # Errors
    ///
    /// `io` when the root or the cgroup root cannot be opened.
    pub fn new(settings: &RouterSettings, timer: Arc<dyn Timer>) -> Result<Direct, PrivError> {
        Direct::with(&settings.root, &settings.ferrobase_bin, settings.shards.cgroup_root.as_deref(), timer)
    }

    /// `Direct` mode over the root `root`, with the binary `ferrobase_bin` and the cgroup root `cgroup_root`.
    ///
    /// # Errors
    ///
    /// `io` when the root or the cgroup root cannot be opened.
    pub fn with(root: &Path, ferrobase_bin: &Path, cgroup_root: Option<&Path>, timer: Arc<dyn Timer>) -> Result<Direct, PrivError> {
        let opened = |error: io::Error| PrivError::Lost(format!("cannot open the root or the cgroup root: {error}"));
        let root_fd = open_root(root).map_err(opened)?;
        let cgroup = cgroup_root.map(CgroupRoot::open).transpose().map_err(opened)?;
        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();
        let ids = UidMap { root_uid: uid, router_uid: uid, router_gid: gid, range: None, own: Some((uid, gid)) };
        let layout = Layout { root: root.to_path_buf(), ferrobase_bin: ferrobase_bin.to_path_buf(), has_cgroup: cgroup.is_some() };
        let (events, _) = broadcast::channel(64);
        Ok(Direct { engine: Engine::new(root.to_path_buf(), root_fd, ids, layout, cgroup, timer, events) })
    }

    /// This `Direct` mode with a lower bound of the entries of a sealed tree (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_seal_entries(self, most: usize) -> Direct {
        Direct { engine: self.engine.with_seal_entries(most) }
    }

    /// This `Direct` mode with the counts of its directory reads in `stats`, which the test owns (a test seam of A8).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_read_stats(self, stats: Arc<crate::fsat::ReadStats>) -> Direct {
        Direct { engine: self.engine.with_read_stats(Some(stats)) }
    }

    /// This `Direct` mode with the owner `owner` that each binary of `bin/` must have in place of the router's uid (a
    /// test seam of the owner check of plan 9-3, ruling 29).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_binary_owner(self, owner: u32) -> Direct {
        Direct { engine: self.engine.with_binary_owner(Some(owner)) }
    }

    /// The events of the children, for a test of the order of the steps.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<crate::child::RunEvent> {
        self.engine.events.subscribe()
    }

    /// Starts the child of `form`; a drop of its handle stops it.
    async fn spawn(&self, form: &SpawnForm) -> Result<ChildHandle, PrivError> {
        let (id, started) = self.engine.spawn(0, form).await?;
        // R-9-2: a build or a package job gets a pid file, so the next start kills it when this router is killed. (A
        // shard has its own pid file, `run/<shard>/<generation>.pid`.) In `Helper` mode the helper ends its children
        // when the router dies (ruling 40).
        let job = !matches!(form, SpawnForm::Shard { .. });
        let (mut exit_tx, exit) = oneshot::channel();
        let control = started.control.clone();
        let mut started_exit = started.exit;
        let (root, pid) = (Arc::clone(&self.engine.root), started.pid);
        ferrobase_spawn::spawn(async move {
            // The write of the pid file is on the task of the child, off the caller's path, and before the watch of
            // the exit: the removal below comes after it.
            if job {
                let file_root = Arc::clone(&root);
                let written = ferrobase_spawn::spawn_blocking(move || crate::jobs::write(&file_root, pid))
                    .await
                    .unwrap_or_else(|error| Err(io::Error::other(error.to_string())));
                match written {
                    Ok(crate::jobs::Written::File) => tracing::info!(pid, pid_file = cfg!(target_os = "linux"), "a job started"),
                    // A job that ended before its pid file needs no file: nothing is left to kill.
                    Ok(crate::jobs::Written::Ended) => tracing::debug!(pid, "a job ended before its pid file"),
                    Err(error) => {
                        tracing::warn!(pid, error = %error, "the pid file of a job cannot be written; a kill of the router can leave the job");
                    }
                }
            }
            let ended = tokio::select! {
                end = &mut started_exit => Some(end),
                () = exit_tx.closed() => None,
            };
            match ended {
                Some(Ok(end)) => {
                    let _ = exit_tx.send(end);
                }
                Some(Err(_)) => {}
                None => {
                    let _ = control.send(crate::child::ChildCmd::Stop);
                    let _ = started_exit.await;
                }
            }
            if job {
                let removed = ferrobase_spawn::spawn_blocking(move || crate::jobs::remove(&root, pid)).await;
                if !matches!(removed, Ok(Ok(()))) {
                    tracing::warn!(pid, "the pid file of a job that ended cannot be removed; the next start removes it");
                }
            }
        });
        Ok(ChildHandle { id: ChildId { epoch: 0, id }, pid: started.pid, lines: started.lines, exit, epoch: 0 })
    }
}

/// The router's client of the root helper (rulings 36, 37 and 40): the control connection of its session, and a new
/// connection for each child. When the helper is lost (a connection ends with no answer, or a child connection ends
/// with no `Exited`), the client is marked lost until [`HelperClient::reconnect`] gets a new `Hello`.
pub struct HelperClient {
    root: PathBuf,
    want: HelloFields,
    expect: Expect,
    /// The session of the last `Hello` and the mark of the loss; the relay of each child holds them too.
    shared: Arc<Shared>,
    /// The timer of the bounds of a reconnect ([`HELPER_WAIT`]) and of the wait for a frame of a request.
    timer: Arc<dyn Timer>,
    /// The count of the progress frames that the requests got (a test seam of R-final-HB).
    #[cfg(feature = "test-support")]
    progress: Arc<tokio::sync::watch::Sender<u64>>,
    /// The count of the first bytes of the frames that the requests read (a test seam of re-review M2).
    #[cfg(feature = "test-support")]
    first_bytes: Arc<tokio::sync::watch::Sender<u64>>,
    /// When set, the next exchange panics after its request went out (a test seam of re-review I2).
    #[cfg(feature = "test-support")]
    panic_next: std::sync::atomic::AtomicBool,
    /// The gate of the next request (a test seam of I3): the request takes its stream, says so, and waits.
    #[cfg(feature = "test-support")]
    request_gate: std::sync::Mutex<Option<RequestGate>>,
    /// The gate of the next spawn after its `Spawned` (a test seam of K2).
    #[cfg(feature = "test-support")]
    spawn_gate: std::sync::Mutex<Option<RequestGate>>,
}

/// The gate of [`HelperClient::hold_next_request`] and [`HelperClient::hold_next_spawn`].
#[cfg(feature = "test-support")]
type RequestGate = (mpsc::UnboundedSender<()>, Arc<tokio::sync::Semaphore>);

/// The session of the last `Hello` and the mark of the loss of the helper.
struct Shared {
    session: std::sync::Mutex<Session>,
    /// True from the loss of the helper to the next `Hello` (ruling 40).
    lost: tokio::sync::watch::Sender<bool>,
}

impl Shared {
    /// The current session.
    fn current(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Marks the helper lost, with one `error` line at the first mark, when `epoch` is the epoch of the current
    /// session. The check and the mark are under the lock of the session, which a reconnect holds while it clears the
    /// mark: a late failure of an older session says nothing of the current one.
    fn mark_lost(&self, epoch: u64, why: &str) {
        let session = self.current();
        if session.epoch != epoch {
            tracing::info!(
                why,
                epoch,
                current = session.epoch,
                "a connection of an older session of the root helper ended; the current session is not lost"
            );
            return;
        }
        if !self.lost.send_replace(true) {
            tracing::error!(why, "the root helper is lost; no org opens until it answers a new Hello");
        }
    }
}

/// One session of the helper: its control connection, its id, the pids that its `Hello` reaped, and its epoch.
struct Session {
    /// The control connection; `None` after an error of an exchange on it (re-review I2): the answers carry no id, so a
    /// late answer on it could be read as the answer of the next request. Each later request of the session is `Lost`.
    control: Arc<Mutex<Option<UnixStream>>>,
    id: u64,
    reaped: Vec<u32>,
    /// The count of the `Hello`s of this client up to this one (the first is 1). The helper counts its session ids
    /// again from its own start, so only the router's own count orders the sessions.
    epoch: u64,
}

impl std::fmt::Debug for HelperClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperClient").field("root", &self.root).field("session", &self.session()).finish_non_exhaustive()
    }
}

/// The owners that the router requires of `helper/` and of the peer of `helper.sock`: root, or the test's own uid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expect {
    /// The owner of `<root>/helper/`.
    pub dir_uid: u32,
    /// The peer uid of the helper.
    pub peer_uid: u32,
}

impl HelperClient {
    /// Connects to the helper of `root`, sends `Hello`, and compares its six fields with `want` (ruling 37).
    ///
    /// # Errors
    ///
    /// [`PrivError::HelperDir`], [`PrivError::PeerNotRoot`], [`PrivError::HelloMismatch`] or [`PrivError::Lost`].
    pub async fn connect(root: &Path, want: &HelloFields) -> Result<HelperClient, PrivError> {
        HelperClient::connect_with(root, want, Expect { dir_uid: 0, peer_uid: 0 }).await
    }

    /// [`HelperClient::connect`] with other owners: a test without root takes its own uid as root.
    ///
    /// # Errors
    ///
    /// As [`HelperClient::connect`].
    #[cfg(feature = "test-support")]
    pub async fn connect_as(root: &Path, want: &HelloFields, expect: Expect) -> Result<HelperClient, PrivError> {
        HelperClient::connect_with(root, want, expect).await
    }

    /// The connect with the owners `expect`.
    async fn connect_with(root: &Path, want: &HelloFields, expect: Expect) -> Result<HelperClient, PrivError> {
        let mut session = hello(root, want, expect).await?;
        session.epoch = 1;
        Ok(HelperClient {
            root: root.to_path_buf(),
            want: want.clone(),
            expect,
            shared: Arc::new(Shared { session: std::sync::Mutex::new(session), lost: tokio::sync::watch::channel(false).0 }),
            timer: Arc::new(SystemTimer),
            #[cfg(feature = "test-support")]
            progress: Arc::new(tokio::sync::watch::channel(0).0),
            #[cfg(feature = "test-support")]
            first_bytes: Arc::new(tokio::sync::watch::channel(0).0),
            #[cfg(feature = "test-support")]
            panic_next: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-support")]
            request_gate: std::sync::Mutex::new(None),
            #[cfg(feature = "test-support")]
            spawn_gate: std::sync::Mutex::new(None),
        })
    }

    /// This client with the timer `timer` for the bounds of a reconnect ([`HELPER_WAIT`]); the default is the system
    /// clock.
    #[must_use]
    pub fn with_timer(mut self, timer: Arc<dyn Timer>) -> HelperClient {
        self.timer = timer;
        self
    }

    /// Holds the next spawn after its `Spawned` came (a test seam of K2): `reached` gets one message there, and the
    /// spawn goes on after one permit of `gate`.
    #[cfg(feature = "test-support")]
    pub fn hold_next_spawn(&self, reached: mpsc::UnboundedSender<()>, gate: Arc<tokio::sync::Semaphore>) {
        *self.spawn_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((reached, gate));
    }

    /// Holds the next request after it took the control stream of its session (a test seam of I3): `reached` gets one
    /// message there, and the request goes on after one permit of `gate`.
    #[cfg(feature = "test-support")]
    pub fn hold_next_request(&self, reached: mpsc::UnboundedSender<()>, gate: Arc<tokio::sync::Semaphore>) {
        *self.request_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((reached, gate));
    }

    /// The count of the progress frames that the requests of this client got (a test seam of R-final-HB): a test
    /// waits for a count before it moves its clock.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn progress_seen(&self) -> tokio::sync::watch::Receiver<u64> {
        self.progress.subscribe()
    }

    /// Makes the next exchange panic after its request went out (a test seam of re-review I2).
    #[cfg(feature = "test-support")]
    pub fn panic_next_exchange(&self) {
        self.panic_next.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The count of the first bytes of the frames that the requests of this client read (a test seam of re-review
    /// M2): a test waits for a count before it moves its clock.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn first_bytes_seen(&self) -> tokio::sync::watch::Receiver<u64> {
        self.first_bytes.subscribe()
    }

    /// Waits at the gate of [`HelperClient::hold_next_request`] when a test set one.
    #[cfg(feature = "test-support")]
    async fn wait_request_gate(&self) {
        wait_gate(&self.request_gate).await;
    }
}

/// Waits at the gate in `slot` when a test set one, and takes it.
#[cfg(feature = "test-support")]
async fn wait_gate(slot: &std::sync::Mutex<Option<RequestGate>>) {
    let gate = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some((reached, gate)) = gate {
        let _ = reached.send(());
        // The test never closes the gate; a closed gate lets the request go on.
        if let Ok(permit) = gate.acquire().await {
            permit.forget();
        }
    }
}

impl HelperClient {
    /// The session id of the last `Hello`.
    #[must_use]
    pub fn session(&self) -> u64 {
        self.shared.current().id
    }

    /// The count of the `Hello`s that this client got: 1 after the connect, one more after each reconnect.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.shared.current().epoch
    }

    /// The pids that the last `Hello` reaped.
    #[must_use]
    pub fn reaped(&self) -> Vec<u32> {
        self.shared.current().reaped.clone()
    }

    /// True from the loss of the helper to the next `Hello` (ruling 40).
    #[must_use]
    pub fn is_lost(&self) -> bool {
        *self.shared.lost.borrow()
    }

    /// The mark of the loss of the helper: true from the loss to the next `Hello`.
    #[must_use]
    pub fn lost(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shared.lost.subscribe()
    }

    /// Connects again after the loss of the helper (ruling 40): the old control connection closes (so a helper that
    /// still lives ends the old session and stops its children), then a new `Hello`, whose six fields must match.
    /// The helper answers it only after each child of the old session exited and its reap ran. Gives the pids that
    /// the reap killed.
    ///
    /// # Errors
    ///
    /// As [`HelperClient::connect`]; the client stays lost.
    pub async fn reconnect(&self) -> Result<Vec<u32>, PrivError> {
        let old = Arc::clone(&self.shared.current().control);
        let drain = async {
            // An exchange in flight holds the lock until its answer or its error. A connection that an error of an
            // exchange discarded is closed already.
            let mut guard = old.lock().await;
            let Some(stream) = guard.as_mut() else { return };
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut *stream).await;
            // The helper ends the old session and then closes the connection; a `Hello` before that end gets `busy`.
            // A lost helper gives the end (or an error) at once.
            let mut rest = [0_u8; 512];
            while matches!(tokio::io::AsyncReadExt::read(&mut *stream, &mut rest).await, Ok(1..)) {}
            *guard = None;
        };
        // A helper that never closes the old connection does not hold the reconnect: at the bound the drain stops, and
        // a `busy` answer of the `Hello` goes to the caller's back-off.
        tokio::select! {
            () = drain => {}
            () = self.timer.sleep(HELPER_WAIT) => {
                tracing::warn!(wait_ms = HELPER_WAIT.as_millis(), "the root helper did not close the old connection in the wait; the router sends its Hello");
            }
        }
        let mut session = tokio::select! {
            session = hello(&self.root, &self.want, self.expect) => session?,
            () = self.timer.sleep(HELPER_WAIT) => {
                return Err(PrivError::Lost("the root helper did not answer the Hello in the wait".to_string()));
            }
        };
        let reaped = session.reaped.clone();
        tracing::info!(session = session.id, reaped = reaped.len(), "the router connected to the root helper again");
        let mut current = self.shared.current();
        session.epoch = current.epoch + 1;
        *current = session;
        // Under the lock of the session: a mark of an older session that comes after this cannot set it again.
        self.shared.lost.send_replace(false);
        drop(current);
        Ok(reaped)
    }

    /// One request on the control connection, and its answer. The exchange runs on its own task, so a caller that
    /// goes away does not cut a frame in two. An error of the connection marks the helper lost when the connection
    /// is still the current one.
    async fn request(&self, request: Request) -> Result<Answer, PrivError> {
        self.request_in(request, None).await
    }

    /// What a request runs at each progress frame and at each first byte of a frame: nothing, apart from the counts of
    /// the test seams.
    fn read_seams(&self) -> ReadSeams {
        #[cfg(feature = "test-support")]
        {
            ReadSeams { progress: Some(Arc::clone(&self.progress)), first_bytes: Some(Arc::clone(&self.first_bytes)) }
        }
        #[cfg(not(feature = "test-support"))]
        {
            ReadSeams::default()
        }
    }

    /// [`HelperClient::request`] on the session of the epoch `only` (when it is set): when the current session has
    /// another epoch, nothing goes out and the answer is `not_owned`. The epoch and the control connection come from
    /// the same session, so a reconnect cannot come between the check and the send (A9).
    ///
    /// While the request waits, a frame must come in each [`wire::BODY_TIME`] on the client's timer, else the helper
    /// is lost (ruling R-final-HB): the helper sends an [`Answer::Progress`] every [`wire::PROGRESS_EVERY`] while it
    /// works, so a slow give or seal goes on, and each progress frame starts the wait again. The rest of a frame after
    /// its first byte must also come in [`wire::BODY_TIME`] (A9).
    async fn request_in(&self, request: Request, only: Option<u64>) -> Result<Answer, PrivError> {
        let (control, epoch) = {
            let session = self.shared.current();
            (Arc::clone(&session.control), session.epoch)
        };
        if only.is_some_and(|only| only != epoch) {
            return Err(PrivError::Code(Code::NotOwned));
        }
        #[cfg(feature = "test-support")]
        self.wait_request_gate().await;
        let timer = Arc::clone(&self.timer);
        let seams = self.read_seams();
        #[cfg(feature = "test-support")]
        let panic_next = self.panic_next.swap(false, std::sync::atomic::Ordering::SeqCst);
        let exchange = ferrobase_spawn::spawn(async move {
            // I2: after an error, or a panic, of the exchange the connection may still bring the answer of this
            // request; the guard drops it under the lock, so no later request of the session uses it.
            let mut held = DiscardUnlessOk { guard: control.lock_owned().await, ok: false };
            let Some(stream) = held.guard.as_mut() else {
                return Err(PrivError::Lost("the control connection to the root helper was lost".to_string()));
            };
            let answer = match wire::write_frame(&mut *stream, &request, MAX_ROUTER_FRAME).await {
                Ok(()) => {
                    #[cfg(feature = "test-support")]
                    assert!(!panic_next, "a panic of the exchange (a test seam)");
                    read_answer_in(stream, &*timer, &seams).await
                }
                Err(error) => Err(lost(error)),
            };
            held.ok = answer.is_ok();
            answer
        });
        let answer = exchange.await.unwrap_or_else(|error| Err(PrivError::Lost(error.to_string())));
        if let Err(PrivError::Lost(why)) = &answer {
            self.shared.mark_lost(epoch, why);
        }
        answer
    }

    /// Starts a child over a new connection: `Spawn`, then `Spawned`, then the `Line`, `Dropped` and `Exited` frames on
    /// the handle. A drop of the handle closes the connection, and the helper stops the child. A lost helper starts no
    /// child.
    async fn spawn(&self, form: SpawnForm) -> Result<ChildHandle, PrivError> {
        if self.is_lost() {
            return Err(PrivError::Lost("the root helper is lost".to_string()));
        }
        let (session, epoch) = {
            let current = self.shared.current();
            (current.id, current.epoch)
        };
        let mut stream = open_stream(&self.root, self.expect).await?;
        wire::write_frame(&mut stream, &Request::Spawn { session, form }, MAX_ROUTER_FRAME).await.map_err(lost)?;
        let (child, pid) = match read_answer(&mut stream).await? {
            Answer::Spawned { child, pid } => (child, pid),
            other => return Err(unexpected(&other)),
        };
        #[cfg(feature = "test-support")]
        wait_gate(&self.spawn_gate).await;
        // A reconnect between the `Spawn` and here ended the session of the child: its handle would carry an old epoch
        // and its exit would say nothing of the current session. The drop of the stream stops the child (the helper
        // stops each child whose connection ends).
        if self.shared.current().epoch != epoch {
            drop(stream);
            return Err(PrivError::Lost("the root helper connected again while the child started".to_string()));
        }
        let (lines_tx, lines) = mpsc::channel(crate::child::LINE_ROOM);
        let (exit_tx, exit) = oneshot::channel();
        ferrobase_spawn::spawn(relay_child(stream, lines_tx, exit_tx, Arc::clone(&self.shared), epoch));
        Ok(ChildHandle { id: ChildId { epoch, id: child }, pid, lines, exit, epoch })
    }
}

/// A connection to the helper of `root` and its `Hello`, whose six fields must be those of `want` (ruling 37).
async fn hello(root: &Path, want: &HelloFields, expect: Expect) -> Result<Session, PrivError> {
    let mut stream = open_stream(root, expect).await?;
    wire::write_frame(&mut stream, &Request::Hello {}, MAX_ROUTER_FRAME).await.map_err(lost)?;
    let answer = read_answer(&mut stream).await?;
    let Answer::Hello { session, uid_base, uid_range, router_uid, router_gid, binary_sha256, cgroup_root, reaped } = answer else {
        return Err(unexpected(&answer));
    };
    let got = HelloFields { uid_base, uid_range, router_uid, router_gid, binary_sha256, cgroup_root };
    if let Some(field) = hello_mismatch(want, &got) {
        return Err(PrivError::HelloMismatch(field));
    }
    // The caller sets the epoch.
    Ok(Session { control: Arc::new(Mutex::new(Some(stream))), id: session, reaped, epoch: 0 })
}

/// Reads the frames of a child connection into the handle, until `Exited`, the end of the connection, or the drop of
/// the handle (which closes the connection). A connection that ends with no `Exited` marks the helper lost before the
/// exit sender drops (ruling 40), when the child is of the current session `epoch`: the end of the shard then sees the
/// loss.
async fn relay_child(
    mut stream: UnixStream,
    lines: mpsc::Sender<ChildLine>,
    mut exit: oneshot::Sender<ChildExit>,
    shared: Arc<Shared>,
    epoch: u64,
) {
    loop {
        let answer = tokio::select! {
            answer = read_answer(&mut stream) => answer,
            () = exit.closed() => return,
        };
        match answer {
            Ok(Answer::Line { stream: from, text }) => {
                let _ = lines.send(ChildLine::Line { stream: from, text }).await;
            }
            Ok(Answer::Dropped { count }) => {
                let _ = lines.send(ChildLine::Dropped { count }).await;
            }
            Ok(Answer::Exited { code, signal }) => {
                let _ = exit.send(ChildExit { code, signal });
                return;
            }
            Ok(other) => {
                shared.mark_lost(epoch, &format!("a child connection got an answer of another kind: {}", other.name()));
                return;
            }
            Err(error) => {
                shared.mark_lost(epoch, &format!("a child connection ended with no exit: {error}"));
                return;
            }
        }
    }
}

/// A [`PrivError::Lost`] of an error of the connection.
fn lost(error: io::Error) -> PrivError {
    PrivError::Lost(error.to_string())
}

/// Reads one answer of the helper.
async fn read_answer(stream: &mut UnixStream) -> Result<Answer, PrivError> {
    let body = wire::read_frame(stream, MAX_HELPER_FRAME, None).await.map_err(|error| PrivError::Lost(error.to_string()))?;
    ferrobase_json::from_slice(&body).map_err(|error| PrivError::Lost(format!("an answer that is not valid: {error}")))
}

/// The held control connection of one exchange. Its drop discards the connection (sets it to `None`, which closes
/// it) unless the exchange ended with an answer: also when the exchange ends by an error or by a panic (re-review I2).
struct DiscardUnlessOk {
    guard: tokio::sync::OwnedMutexGuard<Option<UnixStream>>,
    /// True after an answer.
    ok: bool,
}

impl Drop for DiscardUnlessOk {
    fn drop(&mut self) {
        if !self.ok {
            *self.guard = None;
        }
    }
}

/// The counts of the test seams of a read of answers; empty in a build with no `test-support`.
#[derive(Default)]
struct ReadSeams {
    /// The count of the progress frames.
    progress: Option<Arc<tokio::sync::watch::Sender<u64>>>,
    /// The count of the first bytes of the frames.
    first_bytes: Option<Arc<tokio::sync::watch::Sender<u64>>>,
}

/// Adds 1 to the count of a seam.
fn count(seam: Option<&Arc<tokio::sync::watch::Sender<u64>>>) {
    if let Some(seam) = seam {
        seam.send_modify(|count| *count = count.saturating_add(1));
    }
}

/// The answer of a request of the control connection (ruling R-final-HB): each [`Answer::Progress`] starts the wait
/// again. The first byte of each frame must come in [`wire::BODY_TIME`] on `timer`, and then the rest of the frame in
/// [`wire::BODY_TIME`] after that byte (re-review M2: the two waits do not overlap); else `Lost`.
async fn read_answer_in(stream: &mut UnixStream, timer: &dyn Timer, seams: &ReadSeams) -> Result<Answer, PrivError> {
    loop {
        let mut first = [0_u8; 1];
        let read = tokio::select! {
            biased;
            read = tokio::io::AsyncReadExt::read(stream, &mut first) => read,
            () = timer.sleep(wire::BODY_TIME) => {
                return Err(PrivError::Lost(format!("no frame of the root helper came in {} s while a request waited", wire::BODY_TIME.as_secs())));
            }
        };
        match read {
            Ok(0) => return Err(PrivError::Lost(wire::ReadError::Closed.to_string())),
            Ok(_) => count(seams.first_bytes.as_ref()),
            Err(error) => return Err(lost(error)),
        }
        let body =
            wire::read_frame_rest(stream, first[0], MAX_HELPER_FRAME, timer).await.map_err(|error| PrivError::Lost(error.to_string()))?;
        match ferrobase_json::from_slice(&body).map_err(|error| PrivError::Lost(format!("an answer that is not valid: {error}")))? {
            Answer::Progress {} => count(seams.progress.as_ref()),
            answer => return Ok(answer),
        }
    }
}

/// Opens a connection to `<root>/helper/helper.sock` after the checks of ruling 36: `helper/` is a directory of root
/// that is not a link, and the peer uid of the connection is root.
async fn open_stream(root: &Path, expect: Expect) -> Result<UnixStream, PrivError> {
    let dir = root.join("helper");
    let meta = std::fs::symlink_metadata(&dir).map_err(|_| PrivError::HelperDir(dir.clone()))?;
    if !meta.file_type().is_dir() || meta.uid() != expect.dir_uid {
        return Err(PrivError::HelperDir(dir));
    }
    let stream = UnixStream::connect(root.join(HELPER_SOCKET)).await.map_err(lost)?;
    let peer = stream.peer_cred().map_err(lost)?.uid();
    let peer_ok = if expect.peer_uid == 0 { router_peer_ok(peer) } else { peer == expect.peer_uid };
    if !peer_ok {
        return Err(PrivError::PeerNotRoot(peer));
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt as _;

    use super::*;

    const BUILD_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// The answer of the control connection for a `sealed` frame whose inputs are `inputs` (JSON text).
    async fn sealed_answer(inputs: &str) -> Result<Answer, PrivError> {
        let body = format!(r#"{{"answer":"sealed","key":"{BUILD_ID}-0123456789abcdef","buildId":"{BUILD_ID}","inputs":{inputs}}}"#);
        let (mut helper, mut router) = UnixStream::pair().unwrap();
        let length = u32::try_from(body.len()).unwrap();
        helper.write_all(&length.to_be_bytes()).await.unwrap();
        helper.write_all(body.as_bytes()).await.unwrap();
        read_answer_in(&mut router, &SystemTimer, &ReadSeams::default()).await
    }

    // The helper runs as root, but its answer still goes through the one JSON boundary: a `Sealed.inputs` with a
    // serde_json token key is refused, not parsed a second time.
    #[tokio::test]
    async fn a_sealed_answer_with_a_token_key_in_its_inputs_is_refused() {
        let twin = sealed_answer(r#"{"app":"[1]"}"#).await;
        assert!(matches!(twin, Ok(Answer::Sealed { .. })), "the twin passes: {twin:?}");
        // A key that only looks like the token (a space at its end) is an ordinary key, kept as it is.
        let near = sealed_answer(r#"{"$serde_json::private::RawValue ":"[1]"}"#).await;
        assert!(
            matches!(&near, Ok(Answer::Sealed { inputs, .. }) if *inputs == serde_json::json!({"$serde_json::private::RawValue ": "[1]"})),
            "a near-miss key passes unchanged: {near:?}"
        );
        let answer = sealed_answer(r#"{"$serde_json::private::RawValue":"[1]"}"#).await;
        assert!(
            matches!(&answer, Err(PrivError::Lost(message)) if message.contains("reserved")),
            "a token key in the inputs is refused: {answer:?}"
        );
    }
}
