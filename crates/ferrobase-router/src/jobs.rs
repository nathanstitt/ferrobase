//! The pid files of the jobs of `Direct` mode (ruling R-9-2): each build and package child gets `run/jobs/<pid>.pid`
//! with its pid and its start time (field 22 of `/proc/<pid>/stat`), and the file goes at the end of the child. A
//! router that is killed leaves the file, and its job lives on (a package command can ignore SIGTERM). The start of the
//! next router ([`reap`]) kills each job whose pid still has that start time, with its process group, before the
//! restore of a cut operation (the start reaps before the resume), and removes each file. The start time tells a job
//! from a later process that got the same pid. The router writes and owns `run/jobs/`, and in `Direct` mode each job
//! runs with the router's uid.
//!
//! In `Helper` mode the router writes no job pid file: the root helper ends each child of its session when the router
//! dies (ruling 40). Linux only: another system has no `/proc/<pid>/stat`, so there a killed router can leave a job.
use std::{ffi::OsStr, io, os::fd::OwnedFd};

use crate::fsat;

/// The directory of the job pid files below `run/`.
const JOBS_DIR: &str = "jobs";

/// The suffix of a job pid file.
const PID_SUFFIX: &str = ".pid";

/// The most bytes of a job pid file.
const MAX_PID_FILE: u64 = 64;

/// The start time of the process `pid` in clock ticks since the boot (field 22 of `/proc/<pid>/stat`); `None` when the
/// process is gone or the file has another form.
#[cfg(target_os = "linux")]
fn start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name of the command (field 2) is in parentheses and can hold spaces and parentheses: the fields after the
    // last `)` start with field 3, so field 22 is the 20th of them.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19)?.parse().ok()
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
/// The error of the system; `NotFound` when the process is gone already.
#[cfg(target_os = "linux")]
pub(crate) fn write(root: &OwnedFd, pid: u32) -> io::Result<()> {
    use std::io::Write as _;

    use nix::{
        fcntl::{OFlag, openat},
        sys::stat::Mode,
    };

    let start = start_time(pid).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the job ended before its pid file"))?;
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
    file.sync_all()
}

/// Writes nothing: another system has no start time of a process (see the module text).
///
/// # Errors
///
/// None.
#[cfg(not(target_os = "linux"))]
pub(crate) fn write(_root: &OwnedFd, _pid: u32) -> io::Result<()> {
    Ok(())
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

/// Kills the job `pid` and its process group with SIGKILL when the process still has the start time `start`. True
/// when it sent the kill.
#[cfg(target_os = "linux")]
fn kill_job(pid: u32, start: u64) -> bool {
    use nix::{
        sys::signal::{Signal, kill, killpg},
        unistd::Pid,
    };

    if start_time(pid) != Some(start) {
        return false;
    }
    let Ok(raw) = i32::try_from(pid) else { return false };
    // Each job leads its own process group (`process_group(0)`): the group holds the children of the command too.
    let _ = killpg(Pid::from_raw(raw), Signal::SIGKILL);
    kill(Pid::from_raw(raw), Signal::SIGKILL).is_ok()
}

/// Kills nothing: another system has no start time of a process.
#[cfg(not(target_os = "linux"))]
fn kill_job(_pid: u32, _start: u64) -> bool {
    false
}

/// The reap of the jobs of an earlier router below `run/jobs/` of the open root `root` (blocking): each job whose pid
/// still has the start time of its file gets SIGKILL with its process group (a kill is synchronous: the job runs no more
/// code after it), and each file goes. Gives the pids that it killed. A failure has one `warn` line.
pub(crate) fn reap(root: &OwnedFd) -> Vec<u32> {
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
    for name in fsat::names(&jobs).unwrap_or_default() {
        let name = fsat::text_of(&name);
        match read_file(&jobs, &name) {
            Some((pid, start)) if kill_job(pid, start) => {
                tracing::warn!(pid, "the start killed a leftover job of an earlier router");
                killed.push(pid);
            }
            Some(_) => {}
            None => tracing::warn!(file = %name, "a file in run/jobs/ is not a job pid file; the reap removes it"),
        }
        if let Err(error) = fsat::remove_tree(&jobs, OsStr::new(&name)) {
            tracing::warn!(file = %name, error = %error, "a job pid file cannot be removed");
        }
    }
    killed
}
