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

/// The folders that the worker reads its fonts from, which the service gives as `--read-dir`. omnidoc finds the
/// system fonts on Linux (`omnidoc-layout-font`, `scan.rs`, `system_dirs` and `fontconfig_dirs`) as follows, and the
/// worker has an empty environment, so with no `HOME`, `XDG_CONFIG_HOME` or `FONTCONFIG_FILE`:
///
/// - it reads `/etc/fonts/local.conf`, then `/etc/fonts/fonts.conf`, and each file that they include;
/// - the fonts are in the `<dir>` entries of those files;
/// - when there is no entry, the fonts are in `/usr/share/fonts/` and `/usr/local/share/fonts/`.
///
/// The service reads only the system fontconfig, and never its own environment: a configuration file counts only when
/// its canonical path is under `/etc/fonts` or `/usr/share/fontconfig`. An include or a `<dir>` that starts with `~`,
/// that has the prefix `xdg` or `cwd`, or that is relative with no folder to be relative to, is left out; an include
/// with the default prefix is relative to `/etc/fonts` (never to `FONTCONFIG_PATH`). So the list holds `/etc/fonts`,
/// the folder of each configuration file that was read (an include in `/etc/fonts/conf.d` is often a link to
/// `/usr/share/fontconfig/conf.avail`), and each font folder, in canonical form, existing, sorted, with no repeat.
///
/// A folder that is too wide is refused, with one WARN line for each: `/`, a folder with fewer than two names
/// (`/usr`, `/home`), and a folder that contains the temporary folder of the service (where the private folder of each
/// worker is made). The data folder of the server is not known here; the two-name rule keeps out each folder at the
/// top of the tree, and a data folder is never a font folder of the system fontconfig.
#[cfg(target_os = "linux")]
pub fn worker_read_dirs() -> Vec<PathBuf> {
    let found = system::read_dirs(Path::new("/etc/fonts"), Path::new("/usr/share/fontconfig"), &std::env::temp_dir());
    for (dir, reason) in &found.refused {
        tracing::warn!(dir = %dir.display(), reason, "a font folder is not given to the convert workers");
    }
    found.allowed
}

/// No folder: the worker has no read limit on this system (not Linux).
#[cfg(not(target_os = "linux"))]
pub fn worker_read_dirs() -> Vec<PathBuf> {
    Vec::new()
}

/// The parse of the system fontconfig, with no environment. The roots are arguments, so that a test can give its own.
#[cfg(target_os = "linux")]
mod system {
    use fontconfig_parser::{ConfigPart, DirPrefix};
    use std::collections::HashSet;
    use std::path::{Component, Path, PathBuf};

    /// The read folders, and each refused folder with the reason.
    #[derive(Debug, Default)]
    pub(super) struct Found {
        pub(super) allowed: Vec<PathBuf>,
        pub(super) refused: Vec<(PathBuf, &'static str)>,
    }

    /// The walk of the configuration files.
    struct Walk {
        /// The canonical `/etc/fonts` and `/usr/share/fontconfig`: a configuration file counts only under one of them.
        roots: Vec<PathBuf>,
        /// `/etc/fonts`, as given: the base of an include with the default prefix.
        etc: PathBuf,
        seen: HashSet<PathBuf>,
        config_dirs: Vec<PathBuf>,
        fonts: Vec<PathBuf>,
    }

    /// The read folders of the system fontconfig in `etc` (`/etc/fonts`) and `share` (`/usr/share/fontconfig`), with
    /// the folders that are too wide for `tmp` (the temporary folder of the service) refused.
    pub(super) fn read_dirs(etc: &Path, share: &Path, tmp: &Path) -> Found {
        let roots = [etc, share].into_iter().filter_map(|root| std::fs::canonicalize(root).ok()).collect();
        let mut walk = Walk { roots, etc: etc.to_path_buf(), seen: HashSet::new(), config_dirs: Vec::new(), fonts: Vec::new() };
        // As omnidoc does with no `XDG_CONFIG_HOME` and no `HOME`: a file that is missing or bad is skipped.
        walk.merge(&etc.join("local.conf"));
        walk.merge(&etc.join("fonts.conf"));
        if walk.fonts.is_empty() {
            walk.fonts = vec![PathBuf::from("/usr/share/fonts/"), PathBuf::from("/usr/local/share/fonts/")];
        }
        let tmp = std::fs::canonicalize(tmp).unwrap_or_else(|_| tmp.to_path_buf());
        let mut dirs: Vec<PathBuf> = std::iter::once(etc.to_path_buf())
            .chain(walk.config_dirs)
            .chain(walk.fonts)
            .filter_map(|dir| std::fs::canonicalize(dir).ok())
            .filter(|dir| dir.is_dir())
            .collect();
        dirs.sort();
        dirs.dedup();
        let mut found = Found::default();
        for dir in dirs {
            match too_wide(&dir, &tmp) {
                Some(reason) => found.refused.push((dir, reason)),
                None => found.allowed.push(dir),
            }
        }
        found
    }

    /// Why the canonical folder `dir` is too wide to read, or `None`.
    fn too_wide(dir: &Path, tmp: &Path) -> Option<&'static str> {
        let names = dir.components().filter(|component| matches!(component, Component::Normal(_))).count();
        if names < 2 {
            Some("the folder is the root or has fewer than two names")
        } else if tmp.starts_with(dir) {
            Some("the folder contains the temporary folder of the service")
        } else {
            None
        }
    }

    /// The path of an entry (`path` with `prefix`) of the configuration file `file`, or `None` when it depends on the
    /// environment or on the current folder. `default_base` is the base of a relative path with the default prefix:
    /// `/etc/fonts` for an include, none for a `<dir>` (its default is the current folder).
    fn resolve(prefix: DirPrefix, path: &str, file: &Path, default_base: Option<&Path>) -> Option<PathBuf> {
        if path.starts_with('~') || prefix == DirPrefix::Xdg {
            return None;
        }
        let path = Path::new(path);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        match prefix {
            DirPrefix::Relative => file.parent().map(|parent| parent.join(path)),
            DirPrefix::Default => default_base.map(|base| base.join(path)),
            DirPrefix::Cwd | DirPrefix::Xdg => None,
        }
    }

    impl Walk {
        /// Read the configuration file `file`, once, when its canonical path is under a root.
        fn merge(&mut self, file: &Path) {
            let Ok(canonical) = std::fs::canonicalize(file) else { return };
            if !self.roots.iter().any(|root| canonical.starts_with(root)) || !self.seen.insert(canonical.clone()) {
                return;
            }
            let Ok(text) = std::fs::read_to_string(&canonical) else { return };
            let Ok(parts) = fontconfig_parser::parse_config_parts(&text) else { return };
            self.config_dirs.extend(canonical.parent().map(Path::to_path_buf));
            for part in parts {
                match part {
                    ConfigPart::Dir(dir) => self.fonts.extend(resolve(dir.prefix, &dir.path, file, None)),
                    ConfigPart::ResetDirs => self.fonts.clear(),
                    ConfigPart::Include(include) => {
                        let etc = self.etc.clone();
                        if let Some(path) = resolve(include.prefix, &include.path, file, Some(&etc)) {
                            self.include(&path);
                        }
                    }
                    _ => {}
                }
            }
        }

        /// An include: a file, or each file of a folder whose name starts with a digit and ends with `.conf`, in the
        /// order of the names (as `fontconfig-parser` reads it).
        fn include(&mut self, path: &Path) {
            if path.is_file() {
                self.merge(path);
                return;
            }
            let Ok(entries) = std::fs::read_dir(path) else { return };
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|file| {
                    let name = file.file_name().and_then(std::ffi::OsStr::to_str).unwrap_or_default();
                    name.starts_with(|first: char| first.is_ascii_digit()) && name.ends_with(".conf")
                })
                .collect();
            files.sort();
            for file in files {
                self.merge(&file);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A private folder of the test (mode 0700).
        fn private_dir() -> tempfile::TempDir {
            use std::os::unix::fs::PermissionsExt;
            tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().expect("the folder is made")
        }

        fn write(path: &Path, text: &str) {
            std::fs::write(path, text).expect("the file is written");
        }

        fn config(body: &str) -> String {
            format!(r#"<?xml version="1.0"?><fontconfig>{body}</fontconfig>"#)
        }

        // The entries that depend on the environment add nothing: an include and a `<dir>` with `~` or the prefix `xdg`,
        // and a file outside the roots. The twin: an absolute `<dir>` and an include of the system folder count.
        #[test]
        fn a_home_or_xdg_entry_adds_nothing() {
            let root = private_dir();
            let (etc, share, outside) = (root.path().join("etc"), root.path().join("share"), root.path().join("outside"));
            let (fonts, xdg_fonts, home_fonts) = (root.path().join("fonts"), root.path().join("xdg"), root.path().join("home"));
            for dir in [&etc, &share, &outside, &fonts, &xdg_fonts, &home_fonts, &etc.join("conf.d")] {
                std::fs::create_dir(dir).expect("the folder is made");
            }
            write(&outside.join("user.conf"), &config(&format!("<dir>{}</dir>", home_fonts.display())));
            write(&etc.join("conf.d/10-more.conf"), &config(&format!("<dir>{}</dir>", fonts.display())));
            write(&etc.join("xdg.conf"), &config(&format!("<dir>{}</dir>", home_fonts.display())));
            let body = format!(
                r#"<include ignore_missing="yes">~</include><include ignore_missing="yes">~/.fonts.conf</include>
                <include prefix="xdg" ignore_missing="yes">{etc}/xdg.conf</include><include>{outside}/user.conf</include>
                <dir>~</dir><dir prefix="xdg">{xdg}</dir><include>conf.d</include>"#,
                etc = etc.display(),
                outside = outside.display(),
                xdg = xdg_fonts.display(),
            );
            write(&etc.join("fonts.conf"), &config(&body));
            let found = read_dirs(&etc, &share, &root.path().join("tmp"));
            let canonical = |path: &Path| std::fs::canonicalize(path).expect("the folder exists");
            let mut expected = vec![canonical(&etc), canonical(&etc.join("conf.d")), canonical(&fonts)];
            expected.sort();
            assert_eq!(found.allowed, expected, "refused: {:?}", found.refused);
            let home = std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
            if let Some(home) = home.and_then(|home| std::fs::canonicalize(home).ok()) {
                assert!(!found.allowed.contains(&home), "the home of the test is in the list");
            }
        }

        // A font folder that is a link to `/`, a folder with one name, and a folder that holds the temporary folder are
        // refused. The twin: a link to a deep folder is followed and counts.
        #[test]
        fn a_wide_folder_is_refused() {
            let root = private_dir();
            let (etc, share, deep, tmp) =
                (root.path().join("etc"), root.path().join("share"), root.path().join("a/b"), root.path().join("t"));
            for dir in [&etc, &share, &deep, &tmp.join("w")] {
                std::fs::create_dir_all(dir).expect("the folder is made");
            }
            std::os::unix::fs::symlink("/", root.path().join("to-root")).expect("the link is made");
            std::os::unix::fs::symlink(&deep, root.path().join("to-deep")).expect("the link is made");
            let entries: String =
                ["to-root", "to-deep"].iter().map(|name| format!("<dir>{}</dir>", root.path().join(name).display())).collect();
            let entries = format!("{entries}<dir>/usr</dir><dir>{}</dir>", tmp.display());
            write(&etc.join("fonts.conf"), &config(&entries));
            let found = read_dirs(&etc, &share, &tmp.join("w"));
            let refused: Vec<&PathBuf> = found.refused.iter().map(|(dir, _)| dir).collect();
            let canonical = |path: &Path| std::fs::canonicalize(path).expect("the folder exists");
            assert!(refused.contains(&&PathBuf::from("/")), "refused: {:?}", found.refused);
            assert!(refused.contains(&&PathBuf::from("/usr")), "refused: {:?}", found.refused);
            assert!(refused.contains(&&canonical(&tmp)), "refused: {:?}", found.refused);
            assert!(!found.allowed.iter().any(|dir| dir == Path::new("/") || canonical(&tmp).starts_with(dir)), "{:?}", found.allowed);
            assert!(found.allowed.contains(&canonical(&deep)), "the twin: allowed {:?}", found.allowed);
        }
    }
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
    ///   (measured on Linux 6.12: the suites of the worker and of the service run under the limit, and the PDF of an
    ///   HTML and of a docx in an installed font is the same with and without the limit). The standard streams are
    ///   open already, so the limit does not apply to them.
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
