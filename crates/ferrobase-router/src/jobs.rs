//! The pid files of the jobs of `Direct` mode (ruling R-9-2): each build and package child gets `run/jobs/<pid>.pid`
//! with its pid and its start time (field 22 of `/proc/<pid>/stat`), and the file goes at the end of the child. A
//! router that is killed leaves the file, and its job lives on (a package command can ignore SIGTERM). The start of the
//! next router ([`reap`]) kills each job whose pid still has that start time, with its process group, before the
//! restore of a cut operation (the start reaps before the resume), and removes each file. The start time tells a job
//! from a later process that got the same pid. The router writes and owns `run/jobs/`, and in `Direct` mode each job
//! runs with the router's uid.
//!
//! A known window: the router writes the file after the spawn of the job, on the task that watches the job, through
//! `spawn_blocking`. A router that is killed between the spawn and the end of that write leaves a job with no file,
//! which the next start cannot find. The window is the time until that task runs and the blocking pool does the write;
//! under load it can be longer than the write itself.
//!
//! In `Helper` mode the router writes no job pid file: the root helper ends each child of its session when the router
//! dies (ruling 40). Linux only: another system has no `/proc/<pid>/stat`, so there a killed router can leave a job.
use std::{ffi::OsStr, io, os::fd::OwnedFd};

#[cfg(target_os = "linux")]
use crate::reap::start_time;
use crate::{
    fsat::{self, ReadStats},
    reap::Killed,
};

/// The directory of the job pid files below `run/`.
const JOBS_DIR: &str = "jobs";

/// The suffix of a job pid file.
const PID_SUFFIX: &str = ".pid";

/// The most bytes of a job pid file.
const MAX_PID_FILE: u64 = 64;

/// The result of [`write`](fn@write).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Written {
    /// The pid file is written (on Linux), or the system keeps no pid files (another system).
    File,
    /// The job ended before its pid file: nothing is left to kill, so no file is written.
    #[cfg_attr(not(target_os = "linux"), expect(dead_code, reason = "only the Linux `write` reads the start time of a job"))]
    Ended,
}

/// The name of the pid file of the job `pid`.
fn file_name(pid: u32) -> String {
    format!("{pid}{PID_SUFFIX}")
}

/// Writes the pid file of the job `pid` below `run/` of the open root `root` (blocking): `run/jobs/` (0700) is made when
/// it is absent, and the file (0600) is written and synced with no follow of a link.
///
/// # Errors
///
/// The error of the system.
#[cfg(target_os = "linux")]
pub(crate) fn write(root: &OwnedFd, pid: u32) -> io::Result<Written> {
    use std::io::Write as _;

    use nix::{
        fcntl::{OFlag, openat},
        sys::stat::Mode,
    };

    let Some(start) = start_time(pid) else { return Ok(Written::Ended) };
    let run = fsat::open_dir(root, OsStr::new("run"))?;
    match fsat::mkdir_at(&run, OsStr::new(JOBS_DIR), 0o700) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let jobs = fsat::open_dir(&run, OsStr::new(JOBS_DIR))?;
    let name = fsat::component(OsStr::new(&file_name(pid)))?;
    // A file of an earlier process with this pid is old: the new one replaces it.
    fsat::unlink_at(&jobs, OsStr::new(&file_name(pid)))?;
    let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let fd = openat(&jobs, name.as_c_str(), flags, Mode::from_bits_truncate(0o600)).map_err(fsat::io_error)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(format!("{pid} {start}\n").as_bytes())?;
    file.sync_all()?;
    Ok(Written::File)
}

/// Writes nothing: another system has no start time of a process (see the module text).
///
/// # Errors
///
/// None.
#[cfg(not(target_os = "linux"))]
pub(crate) fn write(_root: &OwnedFd, _pid: u32) -> io::Result<Written> {
    Ok(Written::File)
}

/// Removes the pid file of the job `pid` (blocking); an absent file is no error.
///
/// # Errors
///
/// The error of the system.
pub(crate) fn remove(root: &OwnedFd, pid: u32) -> io::Result<()> {
    let run = fsat::open_dir(root, OsStr::new("run"))?;
    let jobs = match fsat::open_dir(&run, OsStr::new(JOBS_DIR)) {
        Ok(jobs) => jobs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    fsat::unlink_at(&jobs, OsStr::new(&file_name(pid)))
}

/// The pid and the start time of the pid file `name` of `jobs`; `None` for a name or a text of another form.
fn read_file(jobs: &OwnedFd, name: &str) -> Option<(u32, u64)> {
    let pid: u32 = name.strip_suffix(PID_SUFFIX)?.parse().ok()?;
    let bytes = fsat::read_at(jobs, OsStr::new(name), MAX_PID_FILE).ok()??;
    let text = String::from_utf8(bytes).ok()?;
    let mut parts = text.split_whitespace();
    let (file_pid, start) = (parts.next()?.parse::<u32>().ok()?, parts.next()?.parse::<u64>().ok()?);
    (file_pid == pid && pid > 1).then_some((pid, start))
}

/// Kills the job `pid` and its process group with SIGKILL when the process still has the start time `start`. When the
/// job is gone but its group lives on (its children), it kills the group. Gives the processes that it killed.
///
/// A race stays: between the check of the start time and the kill, the job can end and a new process can get its pid,
/// and the kill then reaches that process. It is accepted: the start time check makes the window a few system calls
/// long, and a close needs a pidfd, which this crate does not use.
#[cfg(target_os = "linux")]
fn kill_job(pid: u32, start: u64) -> Vec<Killed> {
    use nix::{
        sys::signal::{Signal, kill, killpg},
        unistd::Pid,
    };

    let Ok(raw) = i32::try_from(pid) else { return Vec::new() };
    match start_time(pid) {
        Some(now) if now == start => {
            // Each job leads its own process group (`process_group(0)`): the group holds the children of the command too.
            let mut killed = crate::reap::group_members(pid);
            let _ = killpg(Pid::from_raw(raw), Signal::SIGKILL);
            let _ = kill(Pid::from_raw(raw), Signal::SIGKILL);
            if !killed.iter().any(|one| one.pid == pid) {
                killed.push(Killed { pid, start: Some(start) });
            }
            killed
        }
        // Another process has the pid: the job is gone, and the group of the pid is not the job's.
        Some(_) => Vec::new(),
        // The job is gone. Linux gives no new process a pid that is the id of a live group, so a group with the id of
        // the job is the job's: its children live on.
        None => {
            let members = crate::reap::group_members(pid);
            if members.is_empty() || is_own_group(pid, &members) {
                return Vec::new();
            }
            let _ = killpg(Pid::from_raw(raw), Signal::SIGKILL);
            members
        }
    }
}

/// True when the process group `group` (with the processes `members`) is the router's own: its id is the router's
/// group, or the router is one of its processes. The reap never kills it, whatever a pid file names.
#[cfg(target_os = "linux")]
fn is_own_group(group: u32, members: &[Killed]) -> bool {
    let own_group = u32::try_from(nix::unistd::getpgrp().as_raw()).ok();
    let own_pid = std::process::id();
    own_group == Some(group) || members.iter().any(|one| one.pid == own_pid)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Item 2 of review 3: the group of the router, by its id or by its member, is never a group to kill.
    #[test]
    fn the_own_group_is_never_killed() {
        let own_group = u32::try_from(nix::unistd::getpgrp().as_raw()).unwrap();
        let own_pid = std::process::id();
        assert!(is_own_group(own_group, &[]), "the id of the router's group");
        let member = [Killed { pid: own_pid, start: start_time(own_pid) }];
        assert!(is_own_group(own_group.wrapping_add(1_000_000), &member), "a group that holds the router");
        let other = [Killed { pid: 1, start: None }];
        assert!(!is_own_group(own_group.wrapping_add(1_000_000), &other), "the twin: another group");
    }
}

/// Kills nothing: another system has no start time of a process.
#[cfg(not(target_os = "linux"))]
fn kill_job(_pid: u32, _start: u64) -> Vec<Killed> {
    Vec::new()
}

/// The reap of the jobs of an earlier router below `run/jobs/` of the open root `root` (blocking): each job whose pid
/// still has the start time of its file gets SIGKILL with its process group, and each file goes. Gives the processes
/// that it killed; the caller waits for their end ([`crate::reap::wait_gone`]). A failure has one `warn` line.
pub(crate) fn reap(root: &OwnedFd, stats: Option<&ReadStats>) -> Vec<Killed> {
    let mut killed = Vec::new();
    let Ok(run) = fsat::open_dir(root, OsStr::new("run")) else { return killed };
    let jobs = match fsat::open_dir(&run, OsStr::new(JOBS_DIR)) {
        Ok(jobs) => jobs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return killed,
        Err(error) => {
            tracing::warn!(error = %error, "run/jobs/ cannot be opened; the reap of leftover jobs skips it");
            return killed;
        }
    };
    // Ruling 36 of plan 9-3: batches of at most LIST_BATCH names from one stream; each file goes after its read, and
    // a file that cannot go does not stop the read. The files go while the stream is open: POSIX `readdir` leaves it
    // open whether a name that is removed or added after the `opendir` comes, and gives each other name once. A name
    // that this loop removed was read already, and a file that the router adds now (no router runs jobs during the
    // start) is reaped at the next start.
    let read = fsat::for_each_name(&jobs, stats, |name| -> io::Result<()> {
        let name = fsat::text_of(&name);
        match read_file(&jobs, &name) {
            Some((pid, start)) => {
                let some = kill_job(pid, start);
                if !some.is_empty() {
                    tracing::warn!(pid, processes = some.len(), "the start killed a leftover job of an earlier router");
                }
                killed.extend(some);
            }
            None => tracing::warn!(file = %name, "a file in run/jobs/ is not a job pid file; the reap removes it"),
        }
        if let Err(error) = fsat::remove_tree(&jobs, OsStr::new(&name)) {
            tracing::warn!(file = %name, error = %error, "a job pid file cannot be removed");
        }
        Ok(())
    });
    if let Err(error) = read {
        tracing::warn!(error = %error, "run/jobs/ cannot be read; the reap of leftover jobs stops there");
    }
    killed
}
