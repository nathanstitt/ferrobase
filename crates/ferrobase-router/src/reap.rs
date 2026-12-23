//! The reap of leftover shards (plan 9-2, rulings 19, 40, 45 and 46): one code for both modes. For each pid file
//! `run/<shard>/<generation>.pid`, the reap connects to `run/<shard>/<generation>/config.sock` and kills the pid only
//! when the connect succeeds and the peer pid of the socket is that pid; it sends no request on that connection. Then
//! it removes the generation directory and the pid file. Each directory is opened from its parent with `O_NOFOLLOW`; on
//! Linux the connect goes through the open descriptor of the generation directory (`/proc/self/fd/<fd>/config.sock`),
//! so a link that a shard puts in place of its directory cannot lead the connect elsewhere.
//!
//! The router writes the pid file and owns `run/<shard>/`, so the reap does not trust them: it kills only when the
//! generation directory and `config.sock` (read with no follow, and a socket) belong to a uid that a child may have
//! ([`UidMap::may_run_child`]: a uid of the range), and the peer uid of the connect is such a uid too. A link or a
//! socket of another process (of root, of the router or of another daemon) kills nothing.
use std::{
    ffi::OsStr,
    os::fd::{AsRawFd as _, OwnedFd},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};

use crate::{
    fsat::{self, Kind, ReadStats},
    helper::checks::{is_shard_name, parse_generation},
    uids::UidMap,
};

/// The suffix of a pid file.
pub const PID_SUFFIX: &str = ".pid";

/// The suffix of the temp file of a pid file before its rename (`<generation>.pid.tmp`).
pub const PID_TMP_SUFFIX: &str = ".pid.tmp";

/// The longest wait of a reap for the end of the processes that it killed. At the bound the start goes on, with one
/// `error` line.
pub const REAP_WAIT: Duration = Duration::from_secs(5);

/// The time between two looks at the process table while a reap waits.
const REAP_POLL: Duration = Duration::from_millis(10);

/// A process that a reap killed: its pid, and its start time (Linux) that tells it from a later process with the pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Killed {
    /// The pid.
    pub(crate) pid: u32,
    /// The start time in clock ticks since the boot (field 22 of `/proc/<pid>/stat`), when it is known.
    pub(crate) start: Option<u64>,
}

/// The fields of `/proc/<pid>/stat` after the name of the command: field 3 (the state) is the first. The name is in
/// parentheses and can hold spaces and parentheses, so the fields start after the last `)`.
#[cfg(target_os = "linux")]
fn stat_fields(pid: u32) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    Some(rest.split_whitespace().map(str::to_string).collect())
}

/// The start time of the process `pid` (field 22 of `/proc/<pid>/stat`); `None` when it is gone or on another system.
pub(crate) fn start_time(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        stat_fields(pid)?.get(19)?.parse().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// The process group (field 5 of `/proc/<pid>/stat`) of the process `pid`.
#[cfg(target_os = "linux")]
pub(crate) fn group_of(pid: u32) -> Option<i32> {
    stat_fields(pid)?.get(2)?.parse().ok()
}

/// The processes of the process group `group`, from a scan of `/proc/*/stat` (field 5), each with its start time.
#[cfg(target_os = "linux")]
pub(crate) fn group_members(group: u32) -> Vec<Killed> {
    let Ok(raw) = i32::try_from(group) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| group_of(*pid) == Some(raw))
        .map(|pid| Killed { pid, start: start_time(pid) })
        .collect()
}

/// True when the process of `killed` is gone: no process has its pid, the process with its pid has another start
/// time, or it is a zombie (`Z`) or dead (`X`) with no thread left but its leader. The state is that of the leader
/// thread only: a killed process with threads shows `Z` while its other threads still end, and its descriptors (the
/// lock of a data directory) close only with its last thread.
pub(crate) fn is_gone(killed: &Killed) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Some(fields) = stat_fields(killed.pid) else { return true };
        let other = killed.start.is_some_and(|start| fields.get(19).and_then(|value| value.parse::<u64>().ok()) != Some(start));
        let dead = matches!(fields.first().map(String::as_str), Some("Z" | "X"));
        let threads = std::fs::read_dir(format!("/proc/{}/task", killed.pid)).map_or(0, Iterator::count);
        other || (dead && threads <= 1)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let Ok(raw) = i32::try_from(killed.pid) else { return true };
        kill(Pid::from_raw(raw), None) == Err(nix::errno::Errno::ESRCH)
    }
}

/// Waits until each process of `killed` is gone, at most [`REAP_WAIT`]: a killed process holds its files (the lock of
/// a data directory) until its end, so an open right after the reap could find the lock held. The wait is on the system
/// clock, not on the router's timer: the end of a process is an event of the system, which a test clock does not move.
/// At the bound it has one `error` line, and the start goes on.
pub(crate) async fn wait_gone(killed: &[Killed]) {
    if killed.is_empty() {
        return;
    }
    let since = std::time::Instant::now();
    loop {
        let all: Vec<Killed> = killed.to_vec();
        let looked =
            ferrobase_spawn::spawn_blocking(move || all.into_iter().filter(|one| !is_gone(one)).map(|one| one.pid).collect::<Vec<u32>>())
                .await;
        // A look that failed proves nothing: each process counts as still there, and the bound still holds.
        let left = looked.unwrap_or_else(|error| {
            tracing::error!(error = %error, "a look at the processes that the reap killed failed; the reap looks again");
            killed.iter().map(|one| one.pid).collect()
        });
        if left.is_empty() {
            return;
        }
        if since.elapsed() >= REAP_WAIT {
            tracing::error!(pids = ?left, wait_ms = REAP_WAIT.as_millis(), "processes that the reap killed did not end in its wait; the start goes on");
            return;
        }
        tokio::time::sleep(REAP_POLL).await;
    }
}

/// The most bytes of a pid file.
const MAX_PID_FILE: u64 = 32;

/// A pid file that the reap found.
#[derive(Debug)]
pub(crate) struct Candidate {
    shard: String,
    generation: u64,
    pid: Option<u32>,
    /// The start time of the shard, when its pid file gives it.
    start: Option<u64>,
    /// The descriptor of `run/<shard>/`: one for all the pid files of that directory (fix round 1, M1).
    shard_dir: Arc<OwnedFd>,
    generation_dir: Option<OwnedFd>,
}

/// The pid files below `run/` of `root` (blocking). A directory of another owner, a link or a bad name is skipped.
pub(crate) fn candidates(root: &OwnedFd, ids: &UidMap, stats: Option<&ReadStats>) -> Vec<Candidate> {
    let mut out = Vec::new();
    let Ok(run) = fsat::open_dir(root, OsStr::new("run")) else { return out };
    if !fsat::facts_of(&run).is_ok_and(|found| found.uid == ids.router_uid) {
        tracing::warn!("run/ is not a directory of the router's uid; the reap skips it");
        return out;
    }
    // Ruling 36 of plan 9-3: each directory is read in batches of at most LIST_BATCH names. A read that fails ends the
    // read of that directory with one `warn` line; the candidates found before it stay.
    let read = fsat::for_each_name(&run, stats, |shard| -> std::io::Result<()> {
        shard_candidates(&run, &fsat::text_of(&shard), ids, stats, &mut out);
        Ok(())
    });
    if let Err(error) = read {
        tracing::warn!(error = %error, "the reap cannot read run/; it stops there");
    }
    out
}

/// The pid files of `run/<shard>/` (blocking), added to `out`; a bad name or a directory of another owner adds none.
fn shard_candidates(run: &OwnedFd, shard: &str, ids: &UidMap, stats: Option<&ReadStats>, out: &mut Vec<Candidate>) {
    if !is_shard_name(shard) {
        return;
    }
    let Ok(shard_dir) = fsat::open_dir(run, OsStr::new(shard)) else { return };
    if !fsat::facts_of(&shard_dir).is_ok_and(|found| found.uid == ids.router_uid) {
        return;
    }
    let shard_dir = Arc::new(shard_dir);
    let read = fsat::for_each_name(&shard_dir, stats, |name| -> std::io::Result<()> {
        let name = fsat::text_of(&name);
        // A7: the temp file of a pid file that a crash cut before its rename; no router writes one now (the reap runs
        // before any start of a shard).
        if name.strip_suffix(PID_TMP_SUFFIX).and_then(parse_generation).is_some() {
            if let Err(error) = fsat::unlink_at(&shard_dir, OsStr::new(&name)) {
                tracing::warn!(shard = %shard, error = %error, "the reap cannot remove the temp file of a pid file");
            }
            return Ok(());
        }
        let Some(generation) = name.strip_suffix(PID_SUFFIX).and_then(parse_generation) else { return Ok(()) };
        // The pid, then (optional) the start time of the shard.
        let (pid, start) = match fsat::read_at(&shard_dir, OsStr::new(&name), MAX_PID_FILE) {
            Ok(Some(bytes)) => {
                let text = String::from_utf8_lossy(&bytes);
                let mut parts = text.split_whitespace();
                let pid = parts.next().and_then(|pid| pid.parse::<u32>().ok()).filter(|pid| *pid > 1);
                (pid, parts.next().and_then(|start| start.parse::<u64>().ok()))
            }
            _ => (None, None),
        };
        let generation_dir = fsat::open_dir(&shard_dir, OsStr::new(&generation.to_string()))
            .ok()
            .filter(|dir| fsat::facts_of(dir).is_ok_and(|found| found.kind == Kind::Dir && ids.may_run_child(found.uid)));
        out.push(Candidate { shard: shard.to_string(), generation, pid, start, shard_dir: Arc::clone(&shard_dir), generation_dir });
        Ok(())
    });
    if let Err(error) = read {
        tracing::warn!(shard = %shard, error = %error, "the reap cannot read a shard directory of run/; it stops there");
    }
}

/// The name of the config socket in a generation directory.
const CONFIG_SOCKET: &str = "config.sock";

/// The path of the config socket of `candidate` for a connect: only when `config.sock`, read with no follow, is a
/// socket of a uid that a child may have.
fn socket_path(root: &Path, candidate: &Candidate, ids: &UidMap) -> Option<PathBuf> {
    let dir = candidate.generation_dir.as_ref()?;
    let found = fsat::facts_at(dir, OsStr::new(CONFIG_SOCKET)).ok()??;
    if found.kind != Kind::Socket || !ids.may_run_child(found.uid) {
        return None;
    }
    if cfg!(target_os = "linux") {
        Some(PathBuf::from(format!("/proc/self/fd/{}/config.sock", dir.as_raw_fd())))
    } else {
        Some(root.join("run").join(&candidate.shard).join(candidate.generation.to_string()).join("config.sock"))
    }
}

/// The peer pid of a connect to the config socket of `candidate`, when the connect succeeds and the peer uid is a uid
/// that a child may have.
async fn peer_pid(root: &Path, candidate: &Candidate, ids: &UidMap) -> Option<u32> {
    let path = socket_path(root, candidate, ids)?;
    let stream = tokio::net::UnixStream::connect(&path).await.ok()?;
    let cred = stream.peer_cred().ok()?;
    if !ids.may_run_child(cred.uid()) {
        return None;
    }
    u32::try_from(cred.pid()?).ok()
}

/// The effective uid of the process `pid`: the second number of the `Uid:` line of `/proc/<pid>/status`.
#[cfg(target_os = "linux")]
fn effective_uid(pid: u32) -> Option<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// True when the process `pid` is the shard of a pid file with the start time `start`: the process has that start
/// time, a uid that a child may have (checklist 61: the root helper never signals a process of another uid), and leads
/// its own process group (each child starts with `process_group(0)`). Linux only.
fn is_own_shard(pid: u32, start: u64, ids: &UidMap) -> bool {
    #[cfg(target_os = "linux")]
    {
        // The effective uid from `Uid:` of `/proc/<pid>/status` (real, effective, saved, file system): the owner of
        // `/proc/<pid>` is root for a process that is not dumpable.
        let uid_ok = effective_uid(pid).is_some_and(|uid| ids.may_run_child(uid));
        let leader = i32::try_from(pid).is_ok_and(|raw| group_of(pid) == Some(raw));
        uid_ok && leader && start_time(pid) == Some(start)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, start, ids);
        false
    }
}

/// Kills the process `pid` and its process group with SIGKILL.
fn kill_pid(pid: u32) {
    let Ok(raw) = i32::try_from(pid) else { return };
    let _ = killpg(Pid::from_raw(raw), Signal::SIGKILL);
    let _ = kill(Pid::from_raw(raw), Signal::SIGKILL);
}

/// What a reap killed: the shards, and the other processes of their groups. The caller waits for the end of both
/// ([`wait_gone`]).
#[derive(Debug, Default)]
pub(crate) struct Reaped {
    /// The leftover shards.
    pub(crate) shards: Vec<Killed>,
    /// The other processes of the groups of the shards (their children).
    pub(crate) group_wait: Vec<Killed>,
}

/// The processes of the group of `pid` before its kill, so that the reap can wait for their end too (Linux; none on
/// another system).
fn members_before_kill(pid: u32) -> Vec<Killed> {
    #[cfg(target_os = "linux")]
    {
        group_members(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Vec::new()
    }
}

/// The reap of `root`: kills each leftover shard whose config socket answers with the pid of its pid file (or, when it
/// does not answer, whose process has the start time of its pid file), with its process group, and removes each
/// generation directory and pid file.
pub(crate) async fn reap(root_fd: &OwnedFd, root: &Path, ids: UidMap, stats: Option<Arc<ReadStats>>) -> Reaped {
    let Ok(root_dup) = root_fd.try_clone() else { return Reaped::default() };
    let found = ferrobase_spawn::spawn_blocking(move || candidates(&root_dup, &ids, stats.as_deref())).await.unwrap_or_default();
    let mut reaped = Vec::new();
    let mut group_wait = Vec::new();
    for candidate in found {
        let peer = peer_pid(root, &candidate, &ids).await;
        match (candidate.pid, peer) {
            (Some(pid), Some(peer)) if pid == peer => {
                let start = start_time(pid);
                let group = members_before_kill(pid);
                // The scan of the group takes time: the kill comes only when the pid still has the start time of the
                // answer, so a process that got the pid since is left alone.
                if start_time(pid) == start {
                    kill_pid(pid);
                    tracing::warn!(shard = %candidate.shard, generation = candidate.generation, pid, "the reap killed a leftover shard");
                    reaped.push(Killed { pid, start });
                    group_wait.extend(group.into_iter().filter(|one| one.pid != pid));
                }
            }
            // A shard that does not answer (hung, or dying after the kill of its group) still holds its data directory.
            // The start time of its pid file, its uid and its own process group tell it from a later process. The scan
            // of the group comes first, and the kill directly after the check.
            (Some(pid), _) if candidate.start.is_some() => {
                let group = members_before_kill(pid);
                if candidate.start.is_some_and(|start| is_own_shard(pid, start, &ids)) {
                    kill_pid(pid);
                    tracing::warn!(
                        shard = %candidate.shard,
                        generation = candidate.generation,
                        pid,
                        "the reap killed a leftover shard that did not answer on its config socket"
                    );
                    reaped.push(Killed { pid, start: candidate.start });
                    group_wait.extend(group.into_iter().filter(|one| one.pid != pid));
                } else {
                    tracing::info!(
                        shard = %candidate.shard,
                        generation = candidate.generation,
                        "the pid file names no live shard; the reap removes it"
                    );
                }
            }
            _ => {
                tracing::info!(
                    shard = %candidate.shard,
                    generation = candidate.generation,
                    "the pid file names no shard that serves its config socket; the reap removes it"
                );
            }
        }
        let Candidate { shard_dir, generation, generation_dir, .. } = candidate;
        drop(generation_dir);
        let removed = ferrobase_spawn::spawn_blocking(move || {
            let pid_file = format!("{generation}{PID_SUFFIX}");
            fsat::remove_tree(&shard_dir, OsStr::new(&generation.to_string()))
                .and_then(|()| fsat::remove_tree(&shard_dir, OsStr::new(&pid_file)))
        })
        .await;
        if !matches!(removed, Ok(Ok(()))) {
            tracing::warn!(generation, "the reap cannot remove a generation directory or its pid file");
        }
    }
    Reaped { shards: reaped, group_wait }
}
