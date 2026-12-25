//! The root helper (plan 9-2, owner answer N1 = B, rulings 35-41): `ferrobase-router helper …`, the only process that
//! runs as root. It serves a closed list of requests ([`wire::Request`]) of the router's uid over
//! `<root>/helper/helper.sock`: a change of owner of a directory below the root, the start of a child with a uid of the
//! range, a signal to a child of the session, and the steps of the builds. Its settings come only from its command line
//! ([`HelperArgs`]); it never reads `router.toml`. It logs to stderr only, and never a value of `set`, of the env, a
//! Sentry DSN, a line of a child or `build.json` (checklist 67).
//!
//! This code path does not reach the front, the proxy, the store or the admin socket (checklist 56).
pub mod checks;
pub mod wire;

use std::{
    ffi::OsStr,
    io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::Timer;
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{OwnedSemaphorePermit, Semaphore, broadcast},
};

use crate::{
    cgroup::CgroupRoot,
    child::{RunEvent, Started},
    engine::Engine,
    forms::{Layout, SpawnForm},
    fsat::{self, Kind},
    lines::ChildLine,
    privileged::{Code, PrivError, sha256_file},
    uids::{UidMap, UidRange},
};
use checks::{HelperFlags, HostHelperSystem, helper_peer_ok, start_checks};
use wire::{Answer, MAX_HELPER_FRAME, MAX_ROUTER_FRAME, PROGRESS_EVERY, ReadError, Request};

/// The socket of the helper below the root (ruling 35): no flag names it.
pub const HELPER_SOCKET: &str = "helper/helper.sock";

/// The most requests a second of one session (ruling 37).
pub const REQUESTS_PER_SECOND: u32 = 200;

/// The most spawns a minute of one session (ruling 37).
pub const SPAWNS_PER_MINUTE: u32 = 60;

/// The time that the accept loop waits after an accept error before it tries again.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// The flags of `ferrobase-router helper` (ruling 35). The root is the global `--root` of the binary. There is no flag
/// for the test mode (ruling 41): only [`HelperConfig::for_test`] makes one, with the feature `test-support`.
#[derive(Debug, Clone, clap::Args)]
pub struct HelperArgs {
    /// The router's uid: the only peer that the helper serves.
    #[arg(long)]
    pub router_uid: u32,
    /// The router's gid: the group of the socket directories of the shards (0710).
    #[arg(long)]
    pub router_gid: u32,
    /// The first uid of the range of the shards and the jobs.
    #[arg(long)]
    pub uid_base: u32,
    /// The count of uids of the range.
    #[arg(long)]
    pub uid_range: u32,
    /// The `ferrobase` binary: the program of each child (a file of root).
    #[arg(long)]
    pub ferrobase_bin: PathBuf,
    /// The delegated cgroup v2 directory of the children. Required: the helper does not start without it (ruling
    /// R-3b-1); its `cgroup.subtree_control` must hold `memory pids cpu`.
    #[arg(long)]
    pub cgroup_root: Option<PathBuf>,
}

/// The settings of a helper.
pub struct HelperConfig {
    flags: HelperFlags,
    /// The test's own uid and gid (ruling 41): the helper then skips the system checks, takes these ids as root and
    /// as the router's, changes each owner to them (a no-op) and sets no uid on a child.
    own: Option<(u32, u32)>,
    events: broadcast::Sender<RunEvent>,
    /// The test seams of the engine.
    #[cfg(feature = "test-support")]
    seams: Seams,
}

/// The test seams of a helper: a fault for each start, a gate of each seal, a recorder of each request, a stop, a hold
/// of each give, a fault of the next give of one target to one owner, the counts of the directory reads, the owner of
/// the binaries of `bin/`, and a gate of each check of a form.
#[cfg(feature = "test-support")]
type Seams = (
    Option<crate::child::StartFault>,
    Option<Arc<tokio::sync::Semaphore>>,
    Option<tokio::sync::mpsc::UnboundedSender<Request>>,
    Option<tokio::sync::watch::Receiver<bool>>,
    Option<tokio::sync::watch::Receiver<bool>>,
    Option<GiveFault>,
    Option<Arc<crate::fsat::ReadStats>>,
    Option<u32>,
    Option<Arc<tokio::sync::Semaphore>>,
);

/// The fault of one give that a test arms at any time (a test seam of K7 and G11): the next `Give` of the target to
/// the owner fails once with the code `io`, before its step. A clone shares the fault.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Default)]
pub struct GiveFault(Arc<Mutex<Option<ArmedGive>>>);

/// An armed give fault: its target, and its owner (`None` is any slot).
#[cfg(feature = "test-support")]
type ArmedGive = (crate::uids::GiveTarget, Option<crate::uids::Owner>);

#[cfg(feature = "test-support")]
impl GiveFault {
    /// Arms the fault for the next give of `target` to `to`; `None` is any slot (not the router).
    pub fn arm(&self, target: crate::uids::GiveTarget, to: Option<crate::uids::Owner>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((target, to));
    }

    /// True once for a give that the armed fault names; the fault is then gone.
    fn take(&self, target: &crate::uids::GiveTarget, to: crate::uids::Owner) -> bool {
        let mut fault = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let hit =
            fault.as_ref().is_some_and(|(one, owner)| one == target && owner.map_or(to != crate::uids::Owner::Router, |owner| owner == to));
        if hit {
            *fault = None;
        }
        hit
    }
}

impl std::fmt::Debug for HelperConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperConfig").field("flags", &self.flags).field("test", &self.own.is_some()).finish_non_exhaustive()
    }
}

impl HelperConfig {
    /// The settings of the flags `args` with the root `root`.
    #[must_use]
    pub fn from_args(root: PathBuf, args: HelperArgs) -> HelperConfig {
        let flags = HelperFlags {
            root,
            router_uid: args.router_uid,
            router_gid: args.router_gid,
            uid_base: args.uid_base,
            uid_range: args.uid_range,
            ferrobase_bin: args.ferrobase_bin,
            cgroup_root: args.cgroup_root,
        };
        HelperConfig {
            flags,
            own: None,
            events: broadcast::channel(256).0,
            #[cfg(feature = "test-support")]
            seams: (None, None, None, None, None, None, None, None, None),
        }
    }

    /// The helper of a test (ruling 41): in the test's process, with the test's uid as root and as the router's uid, a
    /// range of 8 uids above the largest uid that a test meets, the binary `ferrobase_bin`, and no cgroup root.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn for_test(root: &Path, ferrobase_bin: &Path) -> HelperConfig {
        let uid = nix::unistd::geteuid().as_raw();
        let gid = nix::unistd::getegid().as_raw();
        let flags = HelperFlags {
            root: root.to_path_buf(),
            router_uid: uid,
            router_gid: gid,
            uid_base: 3_999_100,
            uid_range: 8,
            ferrobase_bin: ferrobase_bin.to_path_buf(),
            cgroup_root: None,
        };
        HelperConfig {
            flags,
            own: Some((uid, gid)),
            events: broadcast::channel(256).0,
            seams: (None, None, None, None, None, None, None, None, None),
        }
    }

    /// This config with the owner `owner` that each binary of `bin/` must have in place of the test's uid (a test seam
    /// of the owner check of plan 9-3, ruling 29: a test that is not root cannot make a file of another owner).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_binary_owner(mut self, owner: u32) -> HelperConfig {
        self.seams.7 = Some(owner);
        self
    }

    /// This config with the counts of the directory reads of the helper in `stats`, which the test owns (a test seam of
    /// A8, ruling 36 of plan 9-3).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_read_stats(mut self, stats: Arc<crate::fsat::ReadStats>) -> HelperConfig {
        self.seams.6 = Some(stats);
        self
    }

    /// This config with the own group `gid` in place of the test's gid (a test seam of re-review M3): the start then
    /// wants that group on each top directory of the root that it finds, so a test can check the group compare with a
    /// directory of its own gid and no other group on the host.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_own_gid(mut self, gid: u32) -> HelperConfig {
        self.own = self.own.map(|(uid, _)| (uid, gid));
        self
    }

    /// This config with the fault `fault` of one give, which the test arms (a test seam of K7 and G11).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_give_fault(mut self, fault: GiveFault) -> HelperConfig {
        self.seams.5 = Some(fault);
        self
    }

    /// This config with a hold of each give (a test seam of a stuck helper): while `hold` is true, each `Give` waits
    /// before its step, and the control connection answers nothing more.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_give_hold(mut self, hold: tokio::sync::watch::Receiver<bool>) -> HelperConfig {
        self.seams.4 = Some(hold);
        self
    }

    /// This config with a stop (a test seam of the loss of the helper, ruling 40): when `stop` becomes true, the accept
    /// loop and each connection end at once, as at the death of the helper: no `Exited`, no end of the session, and
    /// the children live on (the test kills them, as `KillMode=control-group` does).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_stop(mut self, stop: tokio::sync::watch::Receiver<bool>) -> HelperConfig {
        self.seams.3 = Some(stop);
        self
    }

    /// This config with the cgroup root `cgroup_root` (a test gives a plain directory).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_cgroup_root(mut self, cgroup_root: &Path) -> HelperConfig {
        self.flags.cgroup_root = Some(cgroup_root.to_path_buf());
        self
    }

    /// This config with a fault for the start of each child (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_start_fault(mut self, fault: crate::child::StartFault) -> HelperConfig {
        self.seams.0 = Some(fault);
        self
    }

    /// This config with a gate that each seal waits on after it marked its slot busy; the event
    /// [`RunEvent::SealWaits`] says that a seal waits (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_seal_gate(mut self, gate: Arc<tokio::sync::Semaphore>) -> HelperConfig {
        self.seams.1 = Some(gate);
        self
    }

    /// This config with a gate that each check of a spawn waits on after the hash of its binary; the event
    /// [`RunEvent::CheckWaits`] says that a check waits (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_check_gate(mut self, gate: Arc<tokio::sync::Semaphore>) -> HelperConfig {
        self.seams.8 = Some(gate);
        self
    }

    /// This config with a recorder: each request that parses goes to `requests`, in the order of its arrival (a test
    /// seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_requests(mut self, requests: tokio::sync::mpsc::UnboundedSender<Request>) -> HelperConfig {
        self.seams.2 = Some(requests);
        self
    }

    /// This config with a range of `count` uids.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_uid_range(mut self, count: u32) -> HelperConfig {
        self.flags.uid_range = count;
        self
    }

    /// The events of the children of the helper, for a test that waits on an exit.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<RunEvent> {
        self.events.subscribe()
    }

    /// The flags.
    #[must_use]
    pub fn flags(&self) -> &HelperFlags {
        &self.flags
    }
}

/// A start error of the helper.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    /// A start check (ruling 35).
    #[error(transparent)]
    Start(#[from] checks::StartError),
    /// An error of the system at the start.
    #[error("{what}: {source}")]
    Io {
        /// The step.
        what: String,
        /// The error of the system.
        source: io::Error,
    },
}

/// An [`HelperError::Io`] of the step `what`.
fn step(what: impl Into<String>) -> impl FnOnce(io::Error) -> HelperError {
    let what = what.into();
    move |source| HelperError::Io { what, source }
}

/// The state of the sessions.
#[derive(Default)]
struct Sessions {
    /// The live session, if any.
    live: Option<u64>,
    /// True while a `Hello` waits for the children of an ended session.
    pending: bool,
    /// The last session id.
    last: u64,
    /// The pids that the reaps killed since the last `Hello` answer.
    reaped: Vec<u32>,
    /// The request and spawn windows of the live session.
    requests: Window,
    spawns: Window,
}

/// A count in a window of the timer's clock.
#[derive(Default)]
struct Window {
    start: i64,
    count: u32,
}

impl Window {
    /// True when one more passes in the window of `length_ms` that holds `now_ms`, with at most `most` in it.
    fn admit(&mut self, now_ms: i64, length_ms: i64, most: u32) -> bool {
        let start = now_ms.div_euclid(length_ms);
        if start != self.start {
            self.start = start;
            self.count = 0;
        }
        if self.count >= most {
            return false;
        }
        self.count += 1;
        true
    }
}

/// A running helper.
struct Helper {
    engine: Engine,
    flags: HelperFlags,
    binary_sha256: String,
    sessions: Mutex<Sessions>,
    /// The recorder of the requests (a test seam).
    #[cfg(feature = "test-support")]
    requests: Option<tokio::sync::mpsc::UnboundedSender<Request>>,
    /// The stop of [`HelperConfig::with_stop`] (a test seam).
    #[cfg(feature = "test-support")]
    stop: Option<tokio::sync::watch::Receiver<bool>>,
    /// The hold of [`HelperConfig::with_give_hold`] (a test seam).
    #[cfg(feature = "test-support")]
    give_hold: Option<tokio::sync::watch::Receiver<bool>>,
    /// The fault of [`HelperConfig::with_give_fault`] (a test seam).
    #[cfg(feature = "test-support")]
    give_fault: Option<GiveFault>,
}

/// True once for the give of `target` to `to` that an armed [`GiveFault`] names; in production never.
#[cfg(feature = "test-support")]
fn give_faulted(helper: &Helper, target: &crate::uids::GiveTarget, to: crate::uids::Owner) -> bool {
    helper.give_fault.as_ref().is_some_and(|fault| fault.take(target, to))
}

/// Never true: a build with no feature `test-support` has no give fault.
#[cfg(not(feature = "test-support"))]
fn give_faulted(_helper: &Helper, _target: &crate::uids::GiveTarget, _to: crate::uids::Owner) -> bool {
    false
}

/// Waits while a test holds the gives ([`HelperConfig::with_give_hold`]); in production it never waits.
async fn give_held(helper: &Helper) {
    #[cfg(feature = "test-support")]
    if let Some(mut hold) = helper.give_hold.clone() {
        // A dropped sender lets the give go on.
        let _ = hold.wait_for(|hold| !*hold).await;
    }
    #[cfg(not(feature = "test-support"))]
    let _ = helper;
}

/// Ends when a test stops the helper ([`HelperConfig::with_stop`]); in production it never ends.
async fn stopped(helper: &Helper) {
    #[cfg(feature = "test-support")]
    if let Some(mut stop) = helper.stop.clone()
        && stop.wait_for(|stop| *stop).await.is_ok()
    {
        return;
    }
    #[cfg(not(feature = "test-support"))]
    let _ = helper;
    std::future::pending::<()>().await;
}

/// The lock of the sessions.
fn sessions(helper: &Helper) -> MutexGuard<'_, Sessions> {
    helper.sessions.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The most bytes of a name in a log line of the helper.
pub const MAX_LOGGED_NAME: usize = 96;

/// The text of a name of a request for a log line (security review, item 9): the name when it is short and of
/// `[a-z0-9 ._-]` only (a slug, a shard name, a build name, a child id), else `<unchecked>`. A refused request can hold
/// a name that failed its check: its text is never logged.
#[must_use]
pub fn logged_name(name: &str) -> &str {
    let plain = name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b" ._-".contains(&byte));
    if name.len() <= MAX_LOGGED_NAME && plain { name } else { "<unchecked>" }
}

/// One `warn` line of a refused request: the op name, the code and the name ([`logged_name`]); never a value
/// (checklist 67).
fn refused(op: &'static str, code: Code, name: &str) {
    tracing::warn!(op, code = code.as_str(), name = logged_name(name), "the helper refused a request");
}

/// The code of an error of the engine, and its answer (an `io` answer carries its cause).
fn error_answer(error: &PrivError) -> (Code, Answer) {
    match error {
        PrivError::Io(cause) => (Code::Io, Answer::Error { code: Code::Io, cause: Some(cause.clone()) }),
        other => {
            let code = other.code().unwrap_or(Code::Io);
            (code, refusal(code))
        }
    }
}

/// The `warn` line of a request that failed with `error` (with the cause of an `io` error: a step name and an error
/// number, never a value), and its answer.
fn refused_error(op: &'static str, error: &PrivError, name: &str) -> Answer {
    let (code, reply) = error_answer(error);
    match error {
        PrivError::Io(cause) => {
            tracing::warn!(op, code = code.as_str(), name = logged_name(name), cause = %cause, "the helper refused a request");
        }
        _ => refused(op, code, name),
    }
    reply
}

/// The answer of a refusal with the code `code` and no cause.
fn refusal(code: Code) -> Answer {
    Answer::Error { code, cause: None }
}

/// Runs the helper of `config` until the process ends: the start checks (with no test mode), the umask 077, the
/// directories of ruling 3, the reap, the bind of `helper.sock` (0600 of root, then given to the router's uid), and the
/// accept loop.
///
/// # Errors
///
/// A [`HelperError`] of the start.
pub async fn serve(config: HelperConfig, timer: Arc<dyn Timer>) -> Result<(), HelperError> {
    #[cfg(feature = "test-support")]
    let seams = config.seams.clone();
    let HelperConfig { flags, own, events, .. } = config;
    if own.is_none() {
        nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
        start_checks(&flags, &HostHelperSystem)?;
    }
    let (root_uid, router_uid, router_gid) = match own {
        Some((uid, gid)) => (uid, uid, gid),
        None => (0, flags.router_uid, flags.router_gid),
    };
    let ids = UidMap { root_uid, router_uid, router_gid, range: Some(UidRange { base: flags.uid_base, count: flags.uid_range }), own };
    let root = prepare_root(&flags.root, &ids)?;
    let cgroup = flags.cgroup_root.as_deref().map(CgroupRoot::open).transpose().map_err(step("the cgroup root"))?;
    let bin = flags.ferrobase_bin.clone();
    let binary_sha256 = ferrobase_spawn::spawn_blocking(move || sha256_file(&bin))
        .await
        .map_err(|error| HelperError::Io { what: "the hash of the binary".into(), source: io::Error::other(error) })?
        .map_err(step("the hash of the binary"))?;
    let layout = Layout { root: flags.root.clone(), ferrobase_bin: flags.ferrobase_bin.clone(), has_cgroup: cgroup.is_some() };
    let engine = Engine::new(flags.root.clone(), root, ids, layout, cgroup, timer, events);
    #[cfg(feature = "test-support")]
    let engine = engine
        .with_start_fault(seams.0)
        .with_seal_gate(seams.1)
        .with_read_stats(seams.6)
        .with_binary_owner(seams.7)
        .with_check_gate(seams.8);
    let reaped = engine.reap().await;
    let helper = Arc::new(Helper {
        engine,
        flags,
        binary_sha256,
        sessions: Mutex::new(Sessions { reaped, ..Sessions::default() }),
        #[cfg(feature = "test-support")]
        requests: seams.2,
        #[cfg(feature = "test-support")]
        stop: seams.3,
        #[cfg(feature = "test-support")]
        give_hold: seams.4,
        #[cfg(feature = "test-support")]
        give_fault: seams.5,
    });
    let listener = bind(&helper)?;
    tracing::info!(root = %helper.flags.root.display(), "the root helper serves helper.sock");
    let _ = helper.engine.events.send(RunEvent::Serving);
    accept_loop(listener, helper).await;
    Ok(())
}

/// Makes or checks each directory of the top of the root (rulings 3 and 35), and opens the root.
fn prepare_root(root: &Path, ids: &UidMap) -> Result<OwnedFd, HelperError> {
    let made = |what: &str| step(format!("the directory {what}"));
    // From `/` by descriptors, with no follow of a link at any component of `--root` (a link gives an error that names
    // it); a missing root is made in its parent's descriptor. Each later step uses this descriptor, not the path.
    let root_fd = fsat::open_dir_path_made(root, 0o711).map_err(made("<root>"))?;
    // In the helper of a test the root is a directory of the test, which can hold its own entries.
    if ids.own.is_none() {
        fsat::chown_fd(&root_fd, ids.root_uid, 0).map_err(made("<root>"))?;
    }
    fsat::chmod_fd(&root_fd, 0o711).map_err(made("<root>"))?;
    let root_gid = ids.effective((ids.root_uid, 0)).1;
    let dirs: [(&str, (u32, u32), u32); 7] = [
        ("helper", (ids.root_uid, root_gid), 0o711),
        ("builds", (ids.root_uid, root_gid), 0o711),
        // Plan 9-3, ruling 29: the binaries of a rollout, which only root adds.
        ("bin", (ids.root_uid, root_gid), 0o755),
        ("control", (ids.router_uid, ids.router_gid), 0o700),
        ("orgs", (ids.router_uid, ids.router_gid), 0o711),
        ("run", (ids.router_uid, ids.router_gid), 0o711),
        ("shards", (ids.router_uid, ids.router_gid), 0o711),
    ];
    for (name, (uid, gid), mode) in dirs {
        let found = fsat::facts_at(&root_fd, OsStr::new(name)).map_err(made(name))?;
        match found {
            None => {
                fsat::mkdir_at(&root_fd, OsStr::new(name), mode).map_err(made(name))?;
                let dir = fsat::open_dir(&root_fd, OsStr::new(name)).map_err(made(name))?;
                fsat::chown_fd(&dir, uid, gid).map_err(made(name))?;
                fsat::chmod_fd(&dir, mode).map_err(made(name))?;
            }
            Some(found)
                if found.kind == Kind::Dir
                    && checks::top_dir_ok(
                        checks::TopDir { uid: found.uid, gid: found.gid, mode: found.mode },
                        checks::TopDir { uid, gid, mode },
                    ) => {}
            Some(found) => {
                return Err(checks::StartError(format!(
                    "{}/{name} is not a directory of the uid {uid} and the group {gid} with the mode {mode:04o} (found the uid {}, the group {} and the mode {:04o})",
                    root.display(),
                    found.uid,
                    found.gid,
                    found.mode
                ))
                .into());
            }
        }
    }
    Ok(root_fd)
}

/// Binds `<root>/helper/helper.sock`: the file is made 0600 of root under the umask, then given to the router's uid in
/// the directory `helper/` that only root can write (ruling 35).
fn bind(helper: &Helper) -> Result<UnixListener, HelperError> {
    let ids = helper.engine.ids;
    let dir = fsat::open_dir(&*helper.engine.root, OsStr::new("helper")).map_err(step("helper/"))?;
    let name = OsStr::new("helper.sock");
    if let Some(found) = fsat::facts_at(&dir, name).map_err(step("helper.sock"))? {
        if found.kind != Kind::Socket {
            return Err(checks::StartError("helper/helper.sock is not a socket".to_string()).into());
        }
        fsat::remove_tree(&dir, name).map_err(step("the old helper.sock"))?;
    }
    // On Linux the bind goes through the open descriptor of `helper/` (`/proc/self/fd/<fd>/helper.sock`), so the path of
    // the root is not resolved again; another system has no such path, and binds by the path of the root.
    #[cfg(target_os = "linux")]
    let path = std::path::PathBuf::from(format!("/proc/self/fd/{}/helper.sock", std::os::fd::AsRawFd::as_raw_fd(&dir)));
    #[cfg(not(target_os = "linux"))]
    let path = helper.flags.root.join(HELPER_SOCKET);
    let listener = UnixListener::bind(&path).map_err(step("the bind of helper.sock"))?;
    // The mode goes through the descriptor of `helper/` (a directory that only root can write), and only to the socket
    // that the bind made there: no part of the path of the root is followed again.
    let made = fsat::facts_at(&dir, name).map_err(step("helper.sock"))?;
    if !made.is_some_and(|found| found.kind == Kind::Socket) {
        return Err(checks::StartError("helper/helper.sock is not the socket of the bind".to_string()).into());
    }
    nix::sys::stat::fchmodat(&dir, name, nix::sys::stat::Mode::from_bits_truncate(0o600), nix::sys::stat::FchmodatFlags::FollowSymlink)
        .map_err(|errno| HelperError::Io { what: "the mode of helper.sock".into(), source: fsat::io_error(errno) })?;
    let (uid, gid) = ids.effective((ids.router_uid, ids.router_gid));
    fsat::chown_at(&dir, name, uid, gid).map_err(step("the owner of helper.sock"))?;
    Ok(listener)
}

/// The accept loop: at most `uidRange + 2` connections at a time (more are closed at accept with one `warn`), and only
/// the router's uid (another peer is closed at once with one `warn`).
async fn accept_loop(listener: UnixListener, helper: Arc<Helper>) {
    let most = usize::try_from(helper.flags.uid_range).unwrap_or(usize::MAX).saturating_add(2);
    let places = Arc::new(Semaphore::new(most));
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = stopped(&helper) => return,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error) => {
                tracing::warn!(error = %error, "helper.sock cannot accept a connection; it tries again");
                helper.engine.timer.sleep(ACCEPT_RETRY).await;
                continue;
            }
        };
        let Ok(place) = Arc::clone(&places).try_acquire_owned() else {
            tracing::warn!(most, "helper.sock has its most connections; it closes a new one");
            continue;
        };
        let peer = match stream.peer_cred() {
            Ok(cred) => cred.uid(),
            Err(error) => {
                tracing::warn!(error = %error, "helper.sock cannot read the uid of a peer; it closes the connection");
                continue;
            }
        };
        if !helper_peer_ok(peer, helper.engine.ids.router_uid) {
            tracing::warn!(peer_uid = peer, "helper.sock refuses a peer that is not the router's uid");
            continue;
        }
        let served = Arc::clone(&helper);
        ferrobase_spawn::spawn(async move {
            let watched = Arc::clone(&served);
            tokio::select! {
                () = serve_connection(stream, served, place) => {}
                () = stopped(&watched) => {}
            }
        });
    }
}

/// Writes `answer` as a frame; an error ends the connection.
async fn answer(stream: &mut UnixStream, answer: &Answer) -> bool {
    wire::write_frame(stream, answer, MAX_HELPER_FRAME).await.is_ok()
}

/// The next request of a connection: `None` closes the connection (an end, a frame over its limit or late, or a frame
/// that does not parse; the last two get an answer first).
async fn next_request(stream: &mut UnixStream, helper: &Helper) -> Option<Request> {
    let frame = wire::read_frame(stream, MAX_ROUTER_FRAME, Some(&*helper.engine.timer)).await;
    let body = match frame {
        Ok(body) => body,
        Err(ReadError::TooLong(length)) => {
            tracing::warn!(op = "frame", code = "limit", length, "the helper closes a connection whose frame is over its limit");
            let _ = answer(stream, &refusal(Code::Limit)).await;
            return None;
        }
        Err(ReadError::Timeout) => {
            tracing::warn!(op = "frame", code = "limit", "the helper closes a connection whose frame did not come whole in 30 s");
            return None;
        }
        Err(ReadError::Closed | ReadError::Io(_)) => return None,
    };
    match serde_json::from_slice::<Request>(&body) {
        Ok(request) => {
            #[cfg(feature = "test-support")]
            if let Some(requests) = &helper.requests {
                let _ = requests.send(request.clone());
            }
            Some(request)
        }
        Err(_) => {
            // The text of the error of serde can quote a value of the frame: it is not logged.
            tracing::warn!(op = "frame", code = "refused", "the helper refuses a frame that is not a request and closes the connection");
            let _ = answer(stream, &refusal(Code::Refused)).await;
            None
        }
    }
}

/// Serves one connection: its first request decides its kind (a `Hello` makes the control connection, a `Spawn` a child
/// connection); another first request is refused and closes it.
async fn serve_connection(mut stream: UnixStream, helper: Arc<Helper>, _place: OwnedSemaphorePermit) {
    loop {
        let Some(request) = next_request(&mut stream, &helper).await else { return };
        match request {
            Request::Hello {} => match hello(&helper).await {
                Ok((session, reply)) => {
                    tracing::info!(op = "hello", session, "the helper starts a session");
                    if answer(&mut stream, &reply).await {
                        control(&mut stream, &helper, session).await;
                    }
                    end_session(&helper, session);
                    return;
                }
                Err(code) => {
                    refused("hello", code, "");
                    if !answer(&mut stream, &refusal(code)).await {
                        return;
                    }
                }
            },
            Request::Spawn { session, form } => match spawn(&helper, session, &form).await {
                Ok((child, started)) => {
                    run_child(stream, &helper, child, started).await;
                    return;
                }
                Err(error) => {
                    let reply = refused_error("spawn", &error, form.name());
                    if !answer(&mut stream, &reply).await {
                        return;
                    }
                }
            },
            other => {
                refused(other.name(), Code::Refused, "");
                let _ = answer(&mut stream, &refusal(Code::Refused)).await;
                return;
            }
        }
    }
}

/// Resets the `pending` mark of a `Hello` that did not end (its connection went away).
struct PendingHello<'a>(&'a Helper);

impl Drop for PendingHello<'_> {
    fn drop(&mut self) {
        sessions(self.0).pending = false;
    }
}

/// A `Hello`: `busy` while a session lives (or another `Hello` waits); else it waits until each child of an ended
/// session exited, runs the reap, starts the session and gives its answer (ruling 40).
async fn hello(helper: &Helper) -> Result<(u64, Answer), Code> {
    {
        let mut state = sessions(helper);
        if state.live.is_some() || state.pending {
            return Err(Code::Busy);
        }
        state.pending = true;
    }
    let pending = PendingHello(helper);
    helper.engine.wait_no_children().await;
    let killed = helper.engine.reap().await;
    let mut state = sessions(helper);
    state.reaped.extend(killed);
    state.last += 1;
    let session = state.last;
    state.live = Some(session);
    state.requests = Window::default();
    state.spawns = Window::default();
    let reaped = std::mem::take(&mut state.reaped);
    drop(state);
    drop(pending);
    let flags = &helper.flags;
    let reply = Answer::Hello {
        session,
        uid_base: flags.uid_base,
        uid_range: flags.uid_range,
        router_uid: flags.router_uid,
        router_gid: flags.router_gid,
        binary_sha256: helper.binary_sha256.clone(),
        cgroup_root: flags.cgroup_root.as_ref().map(|path| path.to_string_lossy().into_owned()),
        reaped,
    };
    Ok((session, reply))
}

/// The end of a session: each of its children gets SIGTERM, then SIGKILL after 15 s (ruling 40).
fn end_session(helper: &Helper, session: u64) {
    {
        let mut state = sessions(helper);
        if state.live == Some(session) {
            state.live = None;
        }
    }
    tracing::info!(op = "hello", session, "the session ends; its children stop");
    helper.engine.stop_session(session);
    let _ = helper.engine.events.send(RunEvent::SessionEnded { session });
}

/// True when the session `session` lives and one more request passes its limit; for a spawn, one more spawn too.
fn admit(helper: &Helper, session: u64, spawn: bool) -> Result<(), Code> {
    let now = helper.engine.timer.now_ms();
    let mut state = sessions(helper);
    if state.live != Some(session) {
        return Err(Code::NotOwned);
    }
    if !state.requests.admit(now, 1000, REQUESTS_PER_SECOND) {
        return Err(Code::Limit);
    }
    if spawn && !state.spawns.admit(now, 60_000, SPAWNS_PER_MINUTE) {
        return Err(Code::Limit);
    }
    Ok(())
}

/// The work of one request of a control connection of the session `session` (not a `Spawn`, which the caller refuses):
/// the name for its log line, and its answer.
async fn serve_request(helper: &Helper, session: u64, request: Request) -> (String, Result<Answer, PrivError>) {
    match request {
        Request::Give { target, to } => {
            give_held(helper).await;
            let name = target.name().to_string();
            if give_faulted(helper, &target, to) {
                (name, Err(PrivError::io_step("give (an injected fault)")))
            } else {
                (name, helper.engine.give(target, to).await.map(|plan| Answer::Given { plan }))
            }
        }
        Request::Signal { child, sig } => (child.to_string(), helper.engine.signal(session, child, sig).await.map(|()| Answer::Done {})),
        Request::MakeBuildDir { n, slot } => {
            (format!("tmp-{n} slot {slot}"), helper.engine.make_build_dir(n, slot).await.map(|()| Answer::Done {}))
        }
        Request::SealBuild { n, max_mb } => (
            format!("tmp-{n}"),
            helper.engine.seal_build(n, max_mb).await.map(|sealed| Answer::Sealed {
                key: sealed.key,
                build_id: sealed.build_id,
                inputs: sealed.inputs,
            }),
        ),
        Request::DeleteBuild { name } => (name.dir_name(), helper.engine.delete_build(name).await.map(|()| Answer::Done {})),
        Request::ListBuilds {} => (String::new(), helper.engine.list_builds().await.map(|names| Answer::Builds { names })),
        Request::ListBinaries {} => (String::new(), helper.engine.list_binaries().await.map(|names| Answer::Binaries { names })),
        Request::Hello {} => (String::new(), Err(PrivError::Code(Code::Busy))),
        Request::Spawn { .. } => (String::new(), Err(PrivError::Code(Code::Refused))),
    }
}

/// The control connection of the session `session`: one request at a time, until the connection ends or a frame is
/// refused.
async fn control(stream: &mut UnixStream, helper: &Helper, session: u64) {
    loop {
        let Some(request) = next_request(stream, helper).await else { return };
        let op = request.name();
        if let Err(code) = admit(helper, session, false) {
            refused(op, code, "");
            if !answer(stream, &refusal(code)).await {
                return;
            }
            continue;
        }
        if matches!(request, Request::Spawn { .. }) {
            // A spawn goes on a connection of its own: on the control connection it is a protocol error.
            refused(op, Code::Refused, "");
            let _ = answer(stream, &refusal(Code::Refused)).await;
            return;
        }
        // R-final-HB: while the request runs, a progress frame goes out every `PROGRESS_EVERY`, so the router can tell
        // a slow request from a lost helper. After a failed write no more frames go out, but the request ends: an op of
        // the engine is not cut in the middle.
        let work = serve_request(helper, session, request);
        tokio::pin!(work);
        let mut open = true;
        let (name, result) = loop {
            tokio::select! {
                done = &mut work => break done,
                () = helper.engine.timer.sleep(PROGRESS_EVERY), if open => {
                    open = answer(stream, &Answer::Progress {}).await;
                }
            }
        };
        if !open {
            return;
        }
        let reply = match result {
            Ok(reply) => {
                tracing::info!(op, name = logged_name(&name), "the helper served a request");
                reply
            }
            Err(error) => refused_error(op, &error, &name),
        };
        if !answer(stream, &reply).await {
            return;
        }
    }
}

/// A `Spawn`: the session, its limits, then the start.
async fn spawn(helper: &Helper, session: u64, form: &SpawnForm) -> Result<(u64, Started), PrivError> {
    admit(helper, session, true).map_err(PrivError::Code)?;
    let checked = helper.engine.check(form).await?;
    // N-1 (ruling 40): the session can end during the check (the hash of a binary). The child starts under the lock of
    // the sessions, after a new look at the session: either the end comes first and the spawn is `not_owned`, or the
    // child is in the table before the end, whose stop then reaches it.
    let (child, started) = {
        let state = sessions(helper);
        if state.live != Some(session) {
            return Err(PrivError::Code(Code::NotOwned));
        }
        helper.engine.start_checked(session, form, checked)?
    };
    tracing::info!(op = "spawn", kind = form.kind(), name = %form.name(), slot = ?form.slot(), child, pid = started.pid, "the helper started a child");
    Ok((child, started))
}

/// A child connection after its `Spawned`: relays the lines and the end of the child. A frame of the router or the end
/// of the connection stops the child (ruling 37); the relay goes on until its exit.
async fn run_child(mut stream: UnixStream, helper: &Helper, child: u64, started: Started) {
    let Started { pid, mut lines, mut exit, .. } = started;
    let mut open = answer(&mut stream, &Answer::Spawned { child, pid }).await;
    if !open {
        helper.engine.stop(child);
    }
    let mut reading = open;
    let mut relaying = true;
    let mut probe = [0u8; 1];
    loop {
        tokio::select! {
            line = lines.recv(), if relaying => {
                let Some(line) = line else {
                    relaying = false;
                    continue;
                };
                let frame = match line {
                    ChildLine::Line { stream: from, text } => Answer::Line { stream: from, text },
                    ChildLine::Dropped { count } => Answer::Dropped { count },
                };
                if open && !answer(&mut stream, &frame).await {
                    open = false;
                    helper.engine.stop(child);
                }
            }
            end = &mut exit => {
                // The lines come before the exit on the child's task: take the ones that are left.
                while let Ok(line) = lines.try_recv() {
                    let frame = match line {
                        ChildLine::Line { stream: from, text } => Answer::Line { stream: from, text },
                        ChildLine::Dropped { count } => Answer::Dropped { count },
                    };
                    if open && !answer(&mut stream, &frame).await {
                        open = false;
                    }
                }
                let end = end.unwrap_or(crate::child::ChildExit { code: None, signal: None });
                tracing::info!(op = "spawn", child, pid, code = ?end.code, signal = ?end.signal, "a child of the helper exited");
                if open {
                    let _ = answer(&mut stream, &Answer::Exited { code: end.code, signal: end.signal }).await;
                }
                return;
            }
            read = tokio::io::AsyncReadExt::read(&mut stream, &mut probe), if reading => {
                // The router sends no frame after `Spawn`: a byte or the end of the connection stops the child.
                reading = false;
                if matches!(read, Ok(1..)) {
                    tracing::warn!(op = "spawn", code = "refused", child, "a frame on a child connection; the child stops");
                }
                helper.engine.stop(child);
            }
        }
    }
}
