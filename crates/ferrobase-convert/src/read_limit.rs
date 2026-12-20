//! The read limit of the worker (owner decision 2026-12-19). On Linux the worker limits its own file access with
//! Landlock before it reads a request: it can read and write its private directory and read the folders that the
//! service gives (the font folders), and each other path is refused. So a compromised worker cannot read a file of the
//! server (the database, the keys, the data of another org) and send it back in its answer. macOS has no such limit,
//! and the worker runs there with the file access of the server user.
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

/// What the worker did with its read limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// Landlock limits the file access of the process.
    Limited,
    /// The kernel has no Landlock (not built in, or not enabled at boot). Nothing was limited.
    KernelWithout,
    /// The system has no such limit (not Linux). Nothing was limited.
    NotLinux,
}

/// The paths that the worker can open after the limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadLimit {
    /// The private directory of the worker (mode 0700, made by the service): read and write.
    pub tmpdir: PathBuf,
    /// The folders that the worker can read (the font folders): read only.
    pub read_dirs: Vec<PathBuf>,
}

/// Limit the file access of this process to the paths of `limit`.
///
/// # Errors
/// A path that cannot be opened, or a kernel that refuses the limit.
#[cfg(target_os = "linux")]
pub fn apply(limit: &ReadLimit) -> Result<Applied, String> {
    linux::apply(limit)
}

/// No limit on this system (not Linux).
///
/// # Errors
/// Never on this system.
#[cfg(not(target_os = "linux"))]
pub fn apply(_limit: &ReadLimit) -> Result<Applied, String> {
    Ok(Applied::NotLinux)
}

/// True when the kernel has Landlock. The service asks this once, for its log line; it limits nothing.
#[cfg(target_os = "linux")]
pub fn kernel_has_landlock() -> bool {
    linux::base_ruleset().is_ok()
}

/// False: the system has no Landlock (not Linux).
#[cfg(not(target_os = "linux"))]
pub fn kernel_has_landlock() -> bool {
    false
}

/// The folders that the worker reads its fonts from, which the service gives as `--read-dir`. omnidoc finds the system
/// fonts on Linux (`omnidoc-layout-font`, `scan.rs`, `system_dirs` and `fontconfig_dirs`) as follows, and the worker
/// has an empty environment, so with no `HOME`, `XDG_CONFIG_HOME` or `FONTCONFIG_FILE`:
///
/// - it reads `/etc/fonts/local.conf`, then `/etc/fonts/fonts.conf`, and each file that they include;
/// - the fonts are in the `<dir>` entries of those files;
/// - when there is no entry, the fonts are in `/usr/share/fonts/` and `/usr/local/share/fonts/`.
///
/// So the list holds `/etc/fonts`, the folder of each configuration file that the parse read (an include in
/// `/etc/fonts/conf.d` is often a link to `/usr/share/fontconfig/conf.avail`), and each font folder. An entry that
/// starts with `~` or has the prefix `xdg` names a folder in the home of the user: the worker has no `HOME`, so omnidoc
/// looks for it under `/` (`/.fonts`), not in the home of the server user, and the list leaves it out. Each folder is in its canonical form, and a folder that does not
/// exist is left out. The list is sorted and has no repeat.
#[cfg(target_os = "linux")]
pub fn worker_read_dirs() -> Vec<PathBuf> {
    let mut config = fontconfig_parser::FontConfig::default();
    // As omnidoc does with no `XDG_CONFIG_HOME` and no `HOME`: a file that is missing or bad is skipped.
    let _ = config.merge_config(Path::new("/etc/fonts/local.conf"));
    let _ = config.merge_config(Path::new("/etc/fonts/fonts.conf"));
    let home = home_dirs();
    let mut fonts: Vec<PathBuf> = config
        .dirs
        .into_iter()
        .map(|dir| dir.path)
        .filter(|path| path.is_absolute() && !home.iter().any(|home| path.starts_with(home)))
        .collect();
    if fonts.is_empty() {
        fonts = vec![PathBuf::from("/usr/share/fonts/"), PathBuf::from("/usr/local/share/fonts/")];
    }
    let configs = config.config_files.into_iter().filter_map(|file| file.parent().map(Path::to_path_buf));
    let mut dirs: Vec<PathBuf> = std::iter::once(PathBuf::from("/etc/fonts"))
        .chain(configs)
        .chain(fonts)
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .collect();
    dirs.retain(|dir| dir.is_dir());
    dirs.sort();
    dirs.dedup();
    dirs
}

/// No folder: the worker has no read limit on this system (not Linux).
#[cfg(not(target_os = "linux"))]
pub fn worker_read_dirs() -> Vec<PathBuf> {
    Vec::new()
}

/// The folders that `~` and the prefix `xdg` give in this process: `fontconfig-parser` reads `HOME` and `XDG_DATA_HOME`
/// of the service, which the worker does not have.
#[cfg(target_os = "linux")]
fn home_dirs() -> Vec<PathBuf> {
    ["HOME", "XDG_DATA_HOME"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path != Path::new("/"))
        .collect()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Applied, ReadLimit};
    use landlock::{
        ABI, Access, AccessFs, BitFlags, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
        RulesetError, RulesetStatus,
    };

    /// The base rights (ABI 1), handled with `CompatLevel::HardRequirement`: a kernel that does not handle them has no
    /// Landlock.
    pub(super) fn base_ruleset() -> Result<Ruleset, RulesetError> {
        Ruleset::default().set_compatibility(CompatLevel::HardRequirement).handle_access(AccessFs::from_all(ABI::V1))
    }

    /// The rights in the private directory: read and write a file (a write can truncate a file), make and remove a file
    /// or a directory, and read a directory.
    pub(super) fn tmpdir_rights() -> BitFlags<AccessFs> {
        AccessFs::ReadFile
            | AccessFs::WriteFile
            | AccessFs::Truncate
            | AccessFs::ReadDir
            | AccessFs::MakeReg
            | AccessFs::MakeDir
            | AccessFs::RemoveFile
            | AccessFs::RemoveDir
    }

    /// The rights in a read folder: read a file and read a directory.
    pub(super) fn read_rights() -> BitFlags<AccessFs> {
        AccessFs::ReadFile | AccessFs::ReadDir
    }

    /// The highest ABI that the crate knows. A right that the kernel does not handle is left out (best effort), but the
    /// base rights of `base_ruleset` are a hard requirement.
    const NEWEST: ABI = ABI::V10;

    /// The allow list. Each other path is refused, for each right of `NEWEST` (also execute, make a link, a socket or a
    /// device, and an ioctl on a device).
    ///
    /// - The private directory (`--tmpdir`): omnidoc can write its temporary files there, and the current directory of
    ///   the worker is there. Read and write.
    /// - Each `--read-dir`: the font folders that omnidoc reads (`/usr/share/fonts`, ...) and the fontconfig files that
    ///   name them (`/etc/fonts`, and `/usr/share/fontconfig/conf.avail` for the links in `/etc/fonts/conf.d`); see
    ///   `worker_read_dirs`. Read only.
    /// - The exec of the worker and its libraries happen before the limit, and the worker reads no other file after it
    ///   (measured on Linux 6.12: the suites of the worker and of the service run under the limit, and the PDF of a docx
    ///   is the same with and without the limit). The standard streams are open already, so the limit does not apply to
    ///   them.
    /// - test-support only: `/proc/self/fd`, the folder that `test.fds` lists. A product build has no such rule.
    pub(super) fn apply(limit: &ReadLimit) -> Result<Applied, String> {
        let ruleset = match base_ruleset() {
            Ok(ruleset) => ruleset,
            // The base rights are a fixed, known set, so a refusal of them means that the kernel has no Landlock.
            Err(RulesetError::HandleAccesses(_)) => return Ok(Applied::KernelWithout),
            Err(error) => return Err(format!("the read limit was not made: {error}")),
        };
        let fail = |error: RulesetError| format!("the read limit was not set: {error}");
        let ruleset = ruleset.set_compatibility(CompatLevel::BestEffort).handle_access(AccessFs::from_all(NEWEST)).map_err(fail)?;
        let mut rules = vec![(limit.tmpdir.clone(), tmpdir_rights())];
        rules.extend(limit.read_dirs.iter().map(|dir| (dir.clone(), read_rights())));
        #[cfg(feature = "test-support")]
        rules.push((std::path::PathBuf::from("/proc/self/fd"), BitFlags::from(AccessFs::ReadDir)));
        let mut created = ruleset.create().map_err(fail)?;
        for (path, rights) in rules {
            let fd = PathFd::new(&path).map_err(|error| format!("the read limit cannot open {}: {error}", path.display()))?;
            created = created.add_rule(PathBeneath::new(fd, rights)).map_err(fail)?;
        }
        let status = created.restrict_self().map_err(fail)?;
        if status.ruleset == RulesetStatus::NotEnforced {
            return Err("the kernel did not enforce the read limit".to_string());
        }
        Ok(Applied::Limited)
    }
}
