//! The start, the signals and the end of a child (plan 9-2, rulings 17, 19, 38 and 40): one code for both modes. The
//! child gets the program, the arguments and the environment of its [`ChildSpec`] and nothing else: a clean
//! environment, stdin `/dev/null`, stdout and stderr as pipes (std makes each other descriptor close-on-exec), its own
//! process group, and the uid and gid of its slot. The signal and the wait of a child are on the one task of that
//! child, so its pid cannot be used again between them: a signal is a message to that task, and after the wait no
//! signal goes out.
use std::{process::Stdio, sync::Arc, time::Duration};

use ferrobase_sync::time::Timer;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::{
    cgroup::Cgroup,
    forms::ChildSpec,
    lines::{self, ChildLine},
    privileged::PrivError,
};

/// The time between the SIGTERM of a stop and its SIGKILL (rulings 19 and 40).
pub const KILL_AFTER: Duration = Duration::from_secs(15);

/// The time between two sweeps of what an exited child left (its cgroup, or, with no cgroup, its process group), while
/// a process of it lives.
pub const GROUP_RECHECK: Duration = Duration::from_millis(10);

/// The longest wait, on the timer, for what an exited child left to end and for its lines to end (fix round 2, N3).
/// After it the exit goes to the router and the table entry goes (a next `Hello` is not stopped), but the slot stays
/// quarantined: it is never given again until a later sweep finds what the child left gone.
pub const CLEAR_BOUND: Duration = Duration::from_secs(30);

/// The time between two checks of a quarantined slot.
pub const QUARANTINE_RECHECK: Duration = Duration::from_secs(1);

/// The count of checks of a quarantined slot between two `warn` lines (about one each minute).
pub const QUARANTINE_WARN_EVERY: u32 = 60;

/// The room of the channel of the lines of one child.
pub const LINE_ROOM: usize = 1024;

/// A signal that a request may send (ruling 38): only these two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Sig {
    /// SIGTERM to the process group.
    Term,
    /// SIGKILL to the process group, and `cgroup.kill` when the child has a cgroup.
    Kill,
}

/// The end of a child: its exit code, or the signal that ended it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChildExit {
    /// The exit code.
    pub code: Option<i32>,
    /// The signal.
    pub signal: Option<i32>,
}

/// An event of the root helper and of the children of a [`crate::privileged::Privileged`], for the tests of the order
/// of the steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEvent {
    /// The helper bound `helper.sock` and accepts connections.
    Serving,
    /// A step (the next `Hello`) waits for the exit of `children` children.
    WaitingForChildren {
        /// The count of children that live.
        children: usize,
    },
    /// A session of the helper ended, and its children got their stop.
    SessionEnded {
        /// The session id.
        session: u64,
    },
    /// The SIGTERM of a stop went out and the SIGKILL waits [`KILL_AFTER`] on the timer.
    Termed {
        /// The pid.
        pid: u32,
    },
    /// The child exited, but a process of it lives after a sweep (its cgroup is populated, or, with no cgroup, its
    /// process group has a process): the next sweep comes after [`GROUP_RECHECK`] on the timer.
    GroupLives {
        /// The pid of the child (the id of its process group).
        pid: u32,
    },
    /// The check of a form hashed its binary and waits at its test gate (a test seam).
    CheckWaits,
    /// A seal marked the slot of its build busy and waits at its test gate (a test seam).
    SealWaits {
        /// The number of `builds/tmp-<n>/`.
        n: u32,
    },
    /// A sweep after the end of a child with no cgroup sent SIGKILL to its process group. A child with a cgroup never
    /// gives it (ruling R-3b-3).
    GroupKilled {
        /// The pid of the child.
        pid: u32,
    },
    /// What an exited child left is gone (its cgroup is empty, or, with no cgroup, its process group); its end waits
    /// (at most until [`CLEAR_BOUND`]) for the end of its lines.
    RelayWaits {
        /// The pid of the child.
        pid: u32,
    },
    /// What an exited child left, or its lines, did not end within [`CLEAR_BOUND`]: its exit goes out and
    /// its table entry goes, but its slot stays quarantined.
    Quarantined {
        /// The pid of the child.
        pid: u32,
    },
    /// What a quarantined child left is gone (its cgroup is empty, or, with no cgroup, its process group): its slot is
    /// free.
    Freed {
        /// The pid of the child.
        pid: u32,
    },
    /// The child exited, its table entry went, and its slot is free (or quarantined, after [`RunEvent::Quarantined`]).
    Exited {
        /// The pid.
        pid: u32,
    },
}

/// A message to the task of a child.
#[derive(Debug)]
pub(crate) enum ChildCmd {
    /// A signal; the answer is true when it went out (the child was not yet reaped).
    Signal(Sig, oneshot::Sender<bool>),
    /// A stop: SIGTERM, then SIGKILL after [`KILL_AFTER`].
    Stop,
}

/// A started child.
pub(crate) struct Started {
    /// The pid.
    pub pid: u32,
    /// The lines of its output.
    pub lines: mpsc::Receiver<ChildLine>,
    /// Its end, after the last line.
    pub exit: oneshot::Receiver<ChildExit>,
    /// The messages to its task.
    pub control: mpsc::UnboundedSender<ChildCmd>,
}

/// Sends `signal` to the process group `pid`; a group that is gone is no error.
fn signal_group(pid: u32, signal: Signal) {
    let Ok(raw) = i32::try_from(pid) else { return };
    if let Err(error) = killpg(Pid::from_raw(raw), signal)
        && error != nix::errno::Errno::ESRCH
    {
        tracing::warn!(pid, signal = %signal, error = %error, "a signal to the process group of a child failed");
    }
}

/// A fault that a test injects into the start of a child (a test seam: only `HelperConfig::with_start_fault` of the
/// feature `test-support` sets one; production never has one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartFault {
    /// The write of `cgroup.procs` fails.
    CgroupProcs,
    /// The pipes of the child are missing.
    Pipes,
}

/// The state of a process group, as `killpg(pid, 0)` gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupState {
    /// No process (`ESRCH`).
    Empty,
    /// A process (also a zombie that its new parent did not reap yet).
    Lives,
    /// A process that this process may not signal (`EPERM`): not a process that this process started. In `Direct`
    /// mode a child of the own uid cannot make one; as root it never happens.
    NotOurs,
}

/// The state of the process group `pid`.
fn group_state(pid: u32) -> GroupState {
    let Ok(raw) = i32::try_from(pid) else { return GroupState::Empty };
    match killpg(Pid::from_raw(raw), None) {
        Err(nix::errno::Errno::ESRCH) => GroupState::Empty,
        Err(nix::errno::Errno::EPERM) => GroupState::NotOurs,
        _ => GroupState::Lives,
    }
}

/// The watch of the process group of one exited child with no cgroup (fix round 3, I1; Direct mode and the test
/// helper only, ruling R-3b-3). The group id is safe to signal only while the group has a process: after the first
/// `Empty` (or `NotOurs`) the id can go to an unrelated process that starts a session. From then on the watch never
/// asks the group again and gives `Empty`.
#[derive(Debug, Default)]
pub struct GroupWatch {
    /// True after the first `Empty` or `NotOurs`.
    gone: bool,
}

impl GroupWatch {
    /// The state of the group: `probe` gives it while the group was never seen empty; after that it is `Empty`, and
    /// `probe` is not called. Only a `Lives` result may lead to a signal to the group.
    pub fn look(&mut self, probe: impl FnOnce() -> GroupState) -> GroupState {
        if self.gone {
            return GroupState::Empty;
        }
        let state = probe();
        if state != GroupState::Lives {
            self.gone = true;
        }
        state
    }
}

/// The state of the sweeps of one exited child.
#[derive(Debug, Default)]
struct Sweeps {
    /// The watch of its process group.
    group: GroupWatch,
    /// True after the first `warn` of a fault: later sweeps do not repeat it.
    warned: bool,
}

/// One sweep of what a child left, then true while a process of it lives.
///
/// With a cgroup (Helper mode, ruling R-3b-3) the cgroup is the only means: `cgroup.kill`, then `cgroup.events`. The
/// sweep runs after the wait reaped the leader, so its pid (the group id) can go to an unrelated process at any time:
/// root never signals that group id. A `cgroup.events` that cannot be read counts as a process: no proof that it is
/// empty.
///
/// With no cgroup (Direct mode and the test helper: the own uid) the sweep sends SIGKILL to the process group while
/// [`GroupWatch`] says that it lives, and sends [`RunEvent::GroupKilled`].
fn sweep(pid: u32, cgroup: Option<&Cgroup>, sweeps: &mut Sweeps, events: &broadcast::Sender<RunEvent>) -> bool {
    let Some(cgroup) = cgroup else {
        return match sweeps.group.look(|| group_state(pid)) {
            GroupState::Empty => false,
            GroupState::Lives => {
                signal_group(pid, Signal::SIGKILL);
                let _ = events.send(RunEvent::GroupKilled { pid });
                true
            }
            GroupState::NotOurs => {
                tracing::warn!(pid, "the process group of a child holds a process that this process may not signal");
                false
            }
        };
    };
    if let Err(error) = cgroup.kill() {
        tracing::warn!(cgroup = %cgroup.name(), error = %error, "cgroup.kill of a child failed");
    }
    let lives = match cgroup.populated() {
        Ok(populated) => populated,
        Err(error) => {
            if !sweeps.warned {
                tracing::warn!(cgroup = %cgroup.name(), error = %error, "cgroup.events of a child cannot be read");
            }
            true
        }
    };
    sweeps.warned = true;
    lives
}

/// How the end of what a child left came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cleared {
    /// What the child left is gone: its cgroup is empty, or, with no cgroup, its process group.
    Empty,
    /// [`CLEAR_BOUND`] passed first.
    Bound,
}

/// A wait of the timer.
type Sleep = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;

/// The end of the processes that a child left (security review, fix 2; ruling 40 and checklist 64): after the wait of
/// the child, sweeps ([`sweep`]: `cgroup.kill` with a cgroup, else SIGKILL to the process group) until the cgroup says
/// `populated 0` (or, with no cgroup, the group has no process), or until `bound` ends. A process that left the group
/// (`setsid`) is reached only by the cgroup (the helper on Linux needs `--cgroup-root`, ruling R-3b-1).
async fn clear_group(
    pid: u32,
    cgroup: Option<&Cgroup>,
    timer: &Arc<dyn Timer>,
    events: &broadcast::Sender<RunEvent>,
    bound: &mut Sleep,
    sweeps: &mut Sweeps,
) -> Cleared {
    loop {
        if !sweep(pid, cgroup, sweeps, events) {
            return Cleared::Empty;
        }
        // The wait is made (and so seen by a test clock) before the event goes out.
        let wait = timer.sleep(GROUP_RECHECK);
        let _ = events.send(RunEvent::GroupLives { pid });
        tokio::select! {
            biased;
            () = &mut *bound => return Cleared::Bound,
            () = wait => {}
        }
    }
}

/// The checks of a quarantined slot (the first wait is `first`, made before [`RunEvent::Quarantined`] goes out): a
/// sweep each [`QUARANTINE_RECHECK`] on the timer until what the child left is gone, with a `warn` line each
/// [`QUARANTINE_WARN_EVERY`] checks.
async fn quarantine(
    pid: u32,
    cgroup: Option<&Cgroup>,
    timer: &Arc<dyn Timer>,
    events: &broadcast::Sender<RunEvent>,
    first: Sleep,
    sweeps: &mut Sweeps,
) {
    let mut checks: u32 = 0;
    let mut wait = first;
    loop {
        wait.await;
        wait = timer.sleep(QUARANTINE_RECHECK);
        if !sweep(pid, cgroup, sweeps, events) {
            return;
        }
        checks = checks.wrapping_add(1);
        if checks.is_multiple_of(QUARANTINE_WARN_EVERY) {
            tracing::warn!(pid, "a process of an exited child still lives; its slot stays quarantined");
        }
    }
}

/// What the end of a child needs.
struct End {
    /// The pid of the child: the id of its process group.
    pid: u32,
    /// Its cgroup.
    cgroup: Option<Cgroup>,
    /// The task of its lines.
    relay: Option<tokio::task::JoinHandle<()>>,
    /// The timer.
    timer: Arc<dyn Timer>,
    /// The events.
    events: broadcast::Sender<RunEvent>,
}

/// The end of a child after its wait, on its task: the end of what it left ([`clear_group`]) and the end of its lines,
/// both within one [`CLEAR_BOUND`] on the timer; then the removal of its cgroup, the release of its slot (`on_free`),
/// [`RunEvent::Exited`], the removal of its table entry (`on_exit`) and its exit (`report`). When the bound passes
/// first (fix round 2, N3; fix round 3, I2: a process out of the group can hold a pipe open), the lines stop, the exit
/// and the table entry go at once and the slot is released only after [`quarantine`].
async fn finish(end: End, on_exit: impl FnOnce(), on_free: impl FnOnce(), report: impl FnOnce()) {
    let End { pid, cgroup, mut relay, timer, events } = end;
    let mut bound = timer.sleep(CLEAR_BOUND);
    let mut sweeps = Sweeps::default();
    let mut cleared = clear_group(pid, cgroup.as_ref(), &timer, &events, &mut bound, &mut sweeps).await;
    if cleared == Cleared::Empty
        && let Some(task) = relay.as_mut()
    {
        let _ = events.send(RunEvent::RelayWaits { pid });
        let ended = tokio::select! {
            biased;
            _ = task => true,
            () = &mut bound => false,
        };
        if ended {
            relay = None;
        } else {
            tracing::warn!(pid, "the lines of an exited child did not end within the bound");
            cleared = Cleared::Bound;
        }
    }
    match cleared {
        Cleared::Empty => {
            if let Some(cgroup) = cgroup {
                cgroup.remove();
            }
            on_free();
            // The event goes before the release of the entry: a step that waits for it (the next `Hello`) comes after.
            let _ = events.send(RunEvent::Exited { pid });
            on_exit();
            report();
        }
        Cleared::Bound => {
            tracing::warn!(pid, "a process of an exited child lives after the bound; its slot is quarantined");
            // The lines stop: a process that holds a pipe open no longer holds the exit back.
            if let Some(task) = relay {
                task.abort();
            }
            // The first wait is made (and so seen by a test clock) before the event goes out.
            let first = timer.sleep(QUARANTINE_RECHECK);
            let _ = events.send(RunEvent::Quarantined { pid });
            let _ = events.send(RunEvent::Exited { pid });
            on_exit();
            report();
            quarantine(pid, cgroup.as_ref(), &timer, &events, first, &mut sweeps).await;
            if let Some(cgroup) = cgroup {
                cgroup.remove();
            }
            on_free();
            tracing::info!(pid, "the quarantined slot of an exited child is free");
            let _ = events.send(RunEvent::Freed { pid });
        }
    }
}

/// Sends `sig` to the process group of `pid`, and for `Kill` writes `cgroup.kill` of `cgroup`.
fn send(pid: u32, sig: Sig, cgroup: Option<&Cgroup>) {
    match sig {
        Sig::Term => signal_group(pid, Signal::SIGTERM),
        Sig::Kill => {
            signal_group(pid, Signal::SIGKILL);
            if let Some(cgroup) = cgroup
                && let Err(error) = cgroup.kill()
            {
                tracing::warn!(cgroup = %cgroup.name(), error = %error, "cgroup.kill of a child failed");
            }
        }
    }
}

/// The kill of a child that its task did not reap (plan 9-2, D3; ruling 57): the task of a child owns it, so a drop of
/// that task before the wait (an abort, or the end of the runtime with the router objects) kills the process group of
/// the child, and writes `cgroup.kill` of its cgroup, in a synchronous step. Before the wait the child is not reaped,
/// so its pid, the id of its group, cannot go to another process (the latch of [`GroupWatch`] is for the time after
/// the wait). A child that the task reaped is never signalled here. The guard owns the tokio `Child` and the wait goes
/// through it (fix round 2, M-1): `Drop` of the guard runs before its fields drop, so the kill goes out before the
/// `Child` goes to tokio's orphan reaper, which could reap it and free the pid.
///
/// The kill at the drop does not remove the cgroup and does not call `on_free` (fix round 2, M-3): the task that would
/// do both is the one that is dropped. That is safe only at the end of the runtime, when the router ends with its table
/// of slots. No sweep at a start removes a cgroup that is left over (the reap removes only the run directories and
/// pid files), so the `warn` names the cgroup for the operator. An abort of a child task while the runtime runs does
/// not happen: no code aborts the task of a child.
struct Unreaped {
    /// The pid of the child: the id of its process group.
    pid: u32,
    /// The child, until its wait.
    child: tokio::process::Child,
    /// Its cgroup, which the end of the child takes after the wait.
    cgroup: Option<Cgroup>,
    /// False after the wait.
    armed: bool,
}

impl Unreaped {
    /// The wait reaped the child: no kill at the drop. Gives the cgroup to the end of the child.
    fn reaped(mut self) -> Option<Cgroup> {
        self.armed = false;
        self.cgroup.take()
    }
}

impl Drop for Unreaped {
    fn drop(&mut self) {
        if self.armed {
            let cgroup = self.cgroup.as_ref().map(Cgroup::name);
            tracing::warn!(pid = self.pid, cgroup = ?cgroup, "the task of a live child ended before its wait; the child is killed");
            send(self.pid, Sig::Kill, self.cgroup.as_ref());
        }
    }
}

/// What a child starts: the path of its spec, or a binary of `bin/` that passed its checks (plan 9-3, ruling 29).
pub(crate) enum Program {
    /// The program of the spec (`--ferrobase-bin`), by its path.
    Path,
    /// The open file of a binary of `bin/` that passed its checks ([`crate::binaries::Binaries::check`]). On Linux the
    /// child starts from that open file (`/proc/self/fd/<n>`), so no name is looked up between the check and the `exec`;
    /// elsewhere it starts from the path of the binary ([`execs_open_file`]).
    Verified {
        /// The open file (close-on-exec).
        file: std::os::fd::OwnedFd,
    },
}

/// Whether the OS `os` ([`std::env::consts::OS`]) can `exec` an open file. Only Linux can: macOS refuses `execve` of
/// `/dev/fd/<n>`.
pub(crate) fn execs_open_file(os: &str) -> bool {
    os == "linux"
}

/// The command of a checked binary at the path `checked` with the open file `file`, on the OS `os`. Where the OS can
/// `exec` an open file, the command names that file, so no name is looked up between the check and the `exec`, and the
/// descriptor that the child inherits comes back too. Elsewhere the command names `checked`: the owner of `bin/` can
/// swap the file between the check and the `exec`.
fn verified_command(
    os: &str,
    checked: &std::path::Path,
    file: &std::os::fd::OwnedFd,
) -> nix::Result<(tokio::process::Command, Option<std::os::fd::OwnedFd>)> {
    if !execs_open_file(os) {
        return Ok((tokio::process::Command::new(checked), None));
    }
    // A copy of the descriptor with no close-on-exec is the one that the child gets (a script needs it after the
    // `exec`, as its interpreter opens the path).
    let inherited = nix::unistd::dup(file)?;
    let raw = std::os::fd::AsRawFd::as_raw_fd(&inherited);
    let mut command = tokio::process::Command::new(format!("/proc/self/fd/{raw}"));
    command.arg0(checked);
    Ok((command, Some(inherited)))
}

/// Starts the child of `spec`, in `cgroup` when given (the pid goes to `cgroup.procs` before this returns). `on_free`
/// releases its slot and `on_exit` removes its table entry: this function calls each of them once on each path, also
/// when it gives an error, and never before the end of what the child left (fix round 2, N4). `fault` is a test seam.
/// The caller holds the lock of the spawns of its engine (M-1).
///
/// # Errors
///
/// `io` when the start or the write of `cgroup.procs` fails.
pub(crate) fn start(
    spec: &ChildSpec,
    program: Program,
    cgroup: Option<Cgroup>,
    timer: Arc<dyn Timer>,
    events: broadcast::Sender<RunEvent>,
    fault: Option<StartFault>,
    (on_exit, on_free): (impl FnOnce() + Send + 'static, impl FnOnce() + Send + 'static),
) -> Result<Started, PrivError> {
    // The descriptor that a child inherits is open only during this call, and each spawn of the engine holds the lock
    // of the spawns, so no other child of the process inherits it. For a binary of `bin/`, `spec.program` is its path.
    let (mut command, inherited) = match &program {
        Program::Path => (tokio::process::Command::new(&spec.program), None),
        Program::Verified { file } => match verified_command(std::env::consts::OS, &spec.program, file) {
            Ok(command) => command,
            Err(errno) => {
                let error = std::io::Error::from(errno);
                tracing::warn!(error = %error, "the descriptor of a binary cannot be copied for its child");
                if let Some(cgroup) = cgroup {
                    cgroup.remove();
                }
                on_free();
                on_exit();
                return Err(PrivError::io("copy the descriptor of a binary", &error));
            }
        },
    };
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(false);
    if let Some((uid, gid)) = spec.uid {
        // std calls `setgroups(0)` before `setuid` when root starts a child with a uid: the child has no supplementary
        // group (ruling 26).
        command.uid(uid).gid(gid);
    }
    let spawned = command.spawn();
    // The child has its copy of the descriptor now (or no child started): this process closes its own.
    drop(inherited);
    drop(program);
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            // No process started: nothing to end.
            tracing::warn!(error = %error, "a child cannot start");
            if let Some(cgroup) = cgroup {
                cgroup.remove();
            }
            on_free();
            on_exit();
            return Err(PrivError::io("spawn", &error));
        }
    };
    let Some(pid) = child.id() else {
        // tokio gives no pid only for a child that it already reaped: no process of it is left in its new group.
        tracing::warn!("a child exited before its pid was read");
        on_free();
        on_exit();
        return Err(PrivError::io_step("read the pid of a child"));
    };
    let added = match &cgroup {
        Some(_) if fault == Some(StartFault::CgroupProcs) => Err(std::io::Error::other("an injected fault")),
        Some(cgroup) => cgroup.add(pid),
        None => Ok(()),
    };
    let pipes = match (fault, child.stdout.take(), child.stderr.take()) {
        (Some(StartFault::Pipes), _, _) => None,
        (_, Some(stdout), Some(stderr)) => Some((stdout, stderr)),
        _ => None,
    };
    let (Ok(()), Some((stdout, stderr))) = (&added, pipes) else {
        let failed = if let Err(error) = &added {
            tracing::warn!(error = %error, "cgroup.procs of a child cannot be written; the child is killed");
            PrivError::io("write cgroup.procs", error)
        } else {
            tracing::warn!(pid, "a child has no pipes; it is killed");
            PrivError::io_step("take the pipes of a child")
        };
        // The child and what it left end before its slot is released, as after an exit.
        signal_group(pid, Signal::SIGKILL);
        let end = End { pid, cgroup, relay: None, timer, events };
        ferrobase_spawn::spawn(async move {
            let _ = child.wait().await;
            finish(end, on_exit, on_free, || {}).await;
        });
        return Err(failed);
    };
    let (lines_tx, lines) = mpsc::channel(LINE_ROOM);
    let (exit_tx, exit) = oneshot::channel();
    let (control, mut commands) = mpsc::unbounded_channel();
    let relay = ferrobase_spawn::spawn(lines::relay(stdout, stderr, lines_tx, Arc::clone(&timer)));
    // Made out of the task and moved into it: a task that the runtime drops before its first poll kills the child too.
    let mut unreaped = Unreaped { pid, child, cgroup, armed: true };
    ferrobase_spawn::spawn(async move {
        let mut kill_at: Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> = None;
        let mut listening = true;
        let status = loop {
            tokio::select! {
                status = unreaped.child.wait() => break status,
                command = commands.recv(), if listening => match command {
                    Some(ChildCmd::Signal(sig, done)) => {
                        send(pid, sig, unreaped.cgroup.as_ref());
                        let _ = done.send(true);
                    }
                    Some(ChildCmd::Stop) if kill_at.is_none() => {
                        send(pid, Sig::Term, unreaped.cgroup.as_ref());
                        kill_at = Some(timer.sleep(KILL_AFTER));
                        let _ = events.send(RunEvent::Termed { pid });
                    }
                    Some(ChildCmd::Stop) => {}
                    None => listening = false,
                },
                () = async { if let Some(wait) = kill_at.as_mut() { wait.await } else { std::future::pending().await } } => {
                    send(pid, Sig::Kill, unreaped.cgroup.as_ref());
                    kill_at = Some(Box::pin(std::future::pending()));
                }
            }
        };
        // After the wait (also one that failed: then it is not known if the pid is free) the guard never signals.
        let cgroup = unreaped.reaped();
        // After the wait no signal of a request goes out any more; only the end of what the child left.
        drop(commands);
        let exit = match status {
            Ok(status) => {
                use std::os::unix::process::ExitStatusExt as _;
                ChildExit { code: status.code(), signal: status.signal() }
            }
            Err(error) => {
                tracing::warn!(pid, error = %error, "the wait of a child failed");
                ChildExit { code: None, signal: None }
            }
        };
        let end = End { pid, cgroup, relay: Some(relay), timer, events };
        finish(end, on_exit, on_free, move || {
            let _ = exit_tx.send(exit);
        })
        .await;
    });
    Ok(Started { pid, lines, exit, control })
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, fs::File, os::fd::AsRawFd as _, os::fd::OwnedFd, path::Path};

    use super::verified_command;

    /// The `exec` of a checked binary: of its open file on Linux, of its path on an OS that cannot do that.
    #[test]
    fn a_checked_binary_starts_from_its_path_only_off_linux() {
        let file = OwnedFd::from(File::open("/dev/null").unwrap());
        let checked = Path::new("/root-of-the-test/bin/ferrobase-aa");

        let (command, inherited) = verified_command("macos", checked, &file).unwrap();
        assert_eq!(command.as_std().get_program(), checked.as_os_str());
        assert!(inherited.is_none());

        let (command, inherited) = verified_command("linux", checked, &file).unwrap();
        let number = inherited.unwrap().as_raw_fd();
        assert_eq!(command.as_std().get_program(), OsString::from(format!("/proc/self/fd/{number}")).as_os_str());
    }
}
