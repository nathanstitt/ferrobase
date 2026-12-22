//! The one interface of the privileged steps of the router (plan 9-2, rulings 26, 36, 37, 40, 41 and 46):
//! [`Privileged::Direct`] runs each step in the router with its own uid (no `shards.uidBase`, or a system that is not
//! Linux); [`Privileged::Helper`] sends each step to the root helper over `<root>/helper/helper.sock`. The logic of the
//! router is the same in both modes.
use std::{
    io,
    os::{fd::OwnedFd, unix::fs::MetadataExt as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase_sync::time::Timer;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::{
    net::UnixStream,
    sync::{Mutex, broadcast, mpsc, oneshot},
};

use crate::{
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

/// An error of a privileged step. No variant holds a value of `set`, of the env or of a line.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivError {
    /// A refusal with its fixed code.
    #[error("{}", .0.as_str())]
    Code(Code),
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

/// The id of a child that a [`Privileged`] gave: a number of its session, never a pid (ruling 38).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChildId(pub u64);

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

/// Opens the root `root` with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
///
/// # Errors
///
/// The error of the system.
pub fn open_root(root: &Path) -> io::Result<OwnedFd> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW).open(root)?;
    Ok(OwnedFd::from(file))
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
                HelperClient::connect(&settings.root, &want).await.map(Privileged::Helper)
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
            Privileged::Direct(direct) => direct.spawn(&form),
            Privileged::Helper(client) => client.spawn(form).await,
        }
    }

    /// Sends `sig` to the process group of `child`; `Kill` also writes `cgroup.kill` (ruling 38).
    ///
    /// # Errors
    ///
    /// `not_owned` for a child that this session did not start or that exited.
    pub async fn signal(&self, child: ChildId, sig: Sig) -> Result<(), PrivError> {
        match self {
            Privileged::Direct(direct) => direct.engine.signal(0, child.0, sig).await,
            Privileged::Helper(client) => match client.request(Request::Signal { child: child.0, sig }).await? {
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

    /// Seals `builds/tmp-<n>/` (rulings 10 and 28); a tree whose files hold more than `max_mb` MiB is `limit`.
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

    /// The reap of leftover shards (rulings 19 and 46): `Direct` runs it; `Helper` gives the `reaped` pids of the last
    /// `Hello` (the helper ran it before that answer).
    ///
    /// # Errors
    ///
    /// None in this part; the type leaves room for a later error.
    pub async fn reap(&self) -> Result<Vec<u32>, PrivError> {
        match self {
            Privileged::Direct(direct) => Ok(direct.engine.reap().await),
            Privileged::Helper(client) => Ok(client.reaped.clone()),
        }
    }
}

/// The error of an answer of another kind than the request needs.
fn unexpected(answer: &Answer) -> PrivError {
    match answer {
        Answer::Error { code } => PrivError::Code(*code),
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

    /// The events of the children, for a test of the order of the steps.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<crate::child::RunEvent> {
        self.engine.events.subscribe()
    }

    /// Starts the child of `form`; a drop of its handle stops it.
    fn spawn(&self, form: &SpawnForm) -> Result<ChildHandle, PrivError> {
        let (id, started) = self.engine.spawn(0, form)?;
        let (mut exit_tx, exit) = oneshot::channel();
        let control = started.control.clone();
        let mut started_exit = started.exit;
        ferrobase_spawn::spawn(async move {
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
        });
        Ok(ChildHandle { id: ChildId(id), pid: started.pid, lines: started.lines, exit })
    }
}

/// The router's client of the root helper (rulings 36 and 37): the control connection of its session, and a new
/// connection for each child.
pub struct HelperClient {
    root: PathBuf,
    control: Arc<Mutex<UnixStream>>,
    session: u64,
    reaped: Vec<u32>,
    expect: Expect,
}

impl std::fmt::Debug for HelperClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperClient").field("root", &self.root).field("session", &self.session).finish_non_exhaustive()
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
        Ok(HelperClient { root: root.to_path_buf(), control: Arc::new(Mutex::new(stream)), session, reaped, expect })
    }

    /// The session id of the `Hello`.
    #[must_use]
    pub fn session(&self) -> u64 {
        self.session
    }

    /// One request on the control connection, and its answer. The exchange runs on its own task, so a caller that
    /// goes away does not cut a frame in two.
    async fn request(&self, request: Request) -> Result<Answer, PrivError> {
        let control = Arc::clone(&self.control);
        let exchange = ferrobase_spawn::spawn(async move {
            let mut stream = control.lock().await;
            wire::write_frame(&mut *stream, &request, MAX_ROUTER_FRAME).await.map_err(lost)?;
            read_answer(&mut stream).await
        });
        exchange.await.unwrap_or_else(|error| Err(PrivError::Lost(error.to_string())))
    }

    /// Starts a child over a new connection: `Spawn`, then `Spawned`, then the `Line`, `Dropped` and `Exited` frames on
    /// the handle. A drop of the handle closes the connection, and the helper stops the child.
    async fn spawn(&self, form: SpawnForm) -> Result<ChildHandle, PrivError> {
        let mut stream = open_stream(&self.root, self.expect).await?;
        wire::write_frame(&mut stream, &Request::Spawn { session: self.session, form }, MAX_ROUTER_FRAME).await.map_err(lost)?;
        let (child, pid) = match read_answer(&mut stream).await? {
            Answer::Spawned { child, pid } => (child, pid),
            other => return Err(unexpected(&other)),
        };
        let (lines_tx, lines) = mpsc::channel(crate::child::LINE_ROOM);
        let (exit_tx, exit) = oneshot::channel();
        ferrobase_spawn::spawn(relay_child(stream, lines_tx, exit_tx));
        Ok(ChildHandle { id: ChildId(child), pid, lines, exit })
    }
}

/// Reads the frames of a child connection into the handle, until `Exited`, the end of the connection, or the drop of
/// the handle (which closes the connection).
async fn relay_child(mut stream: UnixStream, lines: mpsc::Sender<ChildLine>, mut exit: oneshot::Sender<ChildExit>) {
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
            Ok(_) | Err(_) => return,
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
    serde_json::from_slice(&body).map_err(|error| PrivError::Lost(format!("an answer that is not valid: {error}")))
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
