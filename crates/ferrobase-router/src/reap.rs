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
};

use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};

use crate::{
    fsat::{self, Kind},
    helper::checks::{is_shard_name, parse_generation},
    uids::UidMap,
};

/// The suffix of a pid file.
pub const PID_SUFFIX: &str = ".pid";

/// The most bytes of a pid file.
const MAX_PID_FILE: u64 = 32;

/// A pid file that the reap found.
#[derive(Debug)]
pub(crate) struct Candidate {
    shard: String,
    generation: u64,
    pid: Option<u32>,
    shard_dir: OwnedFd,
    generation_dir: Option<OwnedFd>,
}

/// The pid files below `run/` of `root` (blocking). A directory of another owner, a link or a bad name is skipped.
pub(crate) fn candidates(root: &OwnedFd, ids: &UidMap) -> Vec<Candidate> {
    let mut out = Vec::new();
    let Ok(run) = fsat::open_dir(root, OsStr::new("run")) else { return out };
    if !fsat::facts_of(&run).is_ok_and(|found| found.uid == ids.router_uid) {
        tracing::warn!("run/ is not a directory of the router's uid; the reap skips it");
        return out;
    }
    for shard in fsat::names(&run).unwrap_or_default() {
        let shard = fsat::text_of(&shard);
        if !is_shard_name(&shard) {
            continue;
        }
        let Ok(shard_dir) = fsat::open_dir(&run, OsStr::new(&shard)) else { continue };
        if !fsat::facts_of(&shard_dir).is_ok_and(|found| found.uid == ids.router_uid) {
            continue;
        }
        for name in fsat::names(&shard_dir).unwrap_or_default() {
            let name = fsat::text_of(&name);
            let Some(generation) = name.strip_suffix(PID_SUFFIX).and_then(parse_generation) else { continue };
            let pid = match fsat::read_at(&shard_dir, OsStr::new(&name), MAX_PID_FILE) {
                Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).trim().parse::<u32>().ok().filter(|pid| *pid > 1),
                _ => None,
            };
            let generation_dir = fsat::open_dir(&shard_dir, OsStr::new(&generation.to_string()))
                .ok()
                .filter(|dir| fsat::facts_of(dir).is_ok_and(|found| found.kind == Kind::Dir && ids.may_run_child(found.uid)));
            let Ok(shard_dir) = shard_dir.try_clone() else { continue };
            out.push(Candidate { shard: shard.clone(), generation, pid, shard_dir, generation_dir });
        }
    }
    out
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

/// Kills the process `pid` and its process group with SIGKILL.
fn kill_pid(pid: u32) {
    let Ok(raw) = i32::try_from(pid) else { return };
    let _ = killpg(Pid::from_raw(raw), Signal::SIGKILL);
    let _ = kill(Pid::from_raw(raw), Signal::SIGKILL);
}

/// The reap of `root`: kills each leftover shard whose config socket answers with the pid of its pid file, removes each
/// generation directory and pid file, and gives the pids that it killed.
pub(crate) async fn reap(root_fd: &OwnedFd, root: &Path, ids: UidMap) -> Vec<u32> {
    let Ok(root_dup) = root_fd.try_clone() else { return Vec::new() };
    let found = ferrobase_spawn::spawn_blocking(move || candidates(&root_dup, &ids)).await.unwrap_or_default();
    let mut reaped = Vec::new();
    for candidate in found {
        let peer = peer_pid(root, &candidate, &ids).await;
        match (candidate.pid, peer) {
            (Some(pid), Some(peer)) if pid == peer => {
                kill_pid(pid);
                tracing::warn!(shard = %candidate.shard, generation = candidate.generation, pid, "the reap killed a leftover shard");
                reaped.push(pid);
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
    reaped
}
