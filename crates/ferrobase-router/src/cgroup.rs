//! The cgroup writer (plan 9-2, rulings 17, 19 and 38): the process that starts a child (the helper in `Helper` mode,
//! the router in `Direct` mode) makes the child's cgroup below the cgroup root, writes its limits, adds the pid of the
//! child, writes `cgroup.kill` for a kill and removes the cgroup after the exit. Each file is opened from the descriptor
//! of the cgroup with `O_WRONLY | O_NOFOLLOW`; only the names `memory.max`, `pids.max`, `cpu.max`, `cgroup.procs` and
//! `cgroup.kill` are written.
use std::{ffi::OsStr, io, os::fd::OwnedFd, path::Path, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{fsat, settings::BuildsSettings};

/// The period of `cpu.max`, in microseconds.
pub const CPU_PERIOD_US: u64 = 100_000;

/// The limits of the cgroup of a child (ruling 38): `memory.max` in MiB, `pids.max`, and `cpu.max` in percent of one
/// CPU (200 is two CPUs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    /// `memory.max`, in MiB.
    pub memory_mb: u64,
    /// `pids.max`.
    pub pids: u64,
    /// `cpu.max`, in percent of one CPU.
    pub cpu: u32,
}

impl Limits {
    /// The limits of a build or a package job (ruling 49): `builds.memoryMb`, `builds.pids` and `builds.cpu`; `None`
    /// when `builds.pids` or `builds.cpu` has no value.
    #[must_use]
    pub fn of_builds(builds: &BuildsSettings) -> Option<Limits> {
        Some(Limits { memory_mb: builds.memory_mb, pids: builds.pids?, cpu: builds.cpu? })
    }

    /// True when each limit is above 0.
    #[must_use]
    pub fn positive(&self) -> bool {
        self.memory_mb > 0 && self.pids > 0 && self.cpu > 0
    }

    /// The text of `memory.max`: the bytes.
    #[must_use]
    pub fn memory_text(&self) -> String {
        self.memory_mb.saturating_mul(1024 * 1024).to_string()
    }

    /// The text of `cpu.max`: `<quota> <period>` in microseconds.
    #[must_use]
    pub fn cpu_text(&self) -> String {
        format!("{} {CPU_PERIOD_US}", u64::from(self.cpu).saturating_mul(CPU_PERIOD_US / 100))
    }
}

/// The cgroup root: a delegated cgroup v2 directory, open once.
#[derive(Debug, Clone)]
pub struct CgroupRoot {
    dir: Arc<OwnedFd>,
}

impl CgroupRoot {
    /// Opens the directory `path` with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn open(path: &Path) -> io::Result<CgroupRoot> {
        use std::os::unix::fs::OpenOptionsExt as _;
        // std adds `O_CLOEXEC` to each open.
        let file = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW).open(path)?;
        Ok(CgroupRoot { dir: Arc::new(OwnedFd::from(file)) })
    }

    /// Makes the cgroup `name` below the root and writes `limits` to it.
    ///
    /// # Errors
    ///
    /// The error of the system (a name that exists too).
    pub fn make(&self, name: &str, limits: &Limits) -> io::Result<Cgroup> {
        fsat::mkdir_at(&*self.dir, OsStr::new(name), 0o755)?;
        let dir = fsat::open_dir(&*self.dir, OsStr::new(name))?;
        let cgroup = Cgroup { root: Arc::clone(&self.dir), dir, name: name.to_string() };
        let written = fsat::write_at(&cgroup.dir, OsStr::new("memory.max"), &limits.memory_text())
            .and_then(|()| fsat::write_at(&cgroup.dir, OsStr::new("pids.max"), &limits.pids.to_string()))
            .and_then(|()| fsat::write_at(&cgroup.dir, OsStr::new("cpu.max"), &limits.cpu_text()));
        if let Err(error) = written {
            cgroup.remove();
            return Err(error);
        }
        Ok(cgroup)
    }
}

/// The cgroup of one child.
#[derive(Debug)]
pub struct Cgroup {
    root: Arc<OwnedFd>,
    dir: OwnedFd,
    name: String,
}

impl Cgroup {
    /// The name of the cgroup below the root.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Adds the process `pid` to the cgroup (`cgroup.procs`).
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn add(&self, pid: u32) -> io::Result<()> {
        fsat::write_at(&self.dir, OsStr::new("cgroup.procs"), &pid.to_string())
    }

    /// Kills each process of the cgroup (`cgroup.kill`).
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn kill(&self) -> io::Result<()> {
        fsat::write_at(&self.dir, OsStr::new("cgroup.kill"), "1")
    }

    /// True while a process is in the cgroup: the line `populated 1` of `cgroup.events` (the kernel writes this file).
    ///
    /// # Errors
    ///
    /// The error of the system; `InvalidData` for a file with no `populated` line.
    pub fn populated(&self) -> io::Result<bool> {
        let bytes = fsat::read_at(&self.dir, OsStr::new("cgroup.events"), 4096)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "cgroup.events is too long"))?;
        let text = String::from_utf8_lossy(&bytes);
        match text.lines().find_map(|line| line.strip_prefix("populated ")).map(str::trim) {
            Some("0") => Ok(false),
            Some("1") => Ok(true),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "cgroup.events has no populated line")),
        }
    }

    /// Removes the cgroup after the exit of its processes. A failure is logged: a cgroup with a process stays.
    pub fn remove(self) {
        let name = self.name.clone();
        drop(self.dir);
        if let Err(error) = nix::unistd::unlinkat(&*self.root, name.as_str(), nix::unistd::UnlinkatFlags::RemoveDir) {
            tracing::warn!(cgroup = %name, error = %error, "the cgroup of a child cannot be removed");
        }
    }
}
