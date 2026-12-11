//! The launcher patch of One (spec section 10): the pnpm patch that this binary embeds, the lock of the SHA-256 of each
//! file that it changes, the command `ota patch` that writes it into an app, and the check that the installed One has
//! it (`ota patch --check`, `ota embed`, `ferrobase fingerprint`).
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The One version that the patch is for.
pub const ONE_VERSION: &str = "2.24.0";

/// The pnpm patch of One (`patches/one@2.24.0.patch` of an app).
pub const PATCH: &str = include_str!("one-2.24.0.patch");

/// The lock of the patch: the line `one <version>`, then for each file that the patch changes one line `<path>`, the
/// SHA-256 of the published file and the SHA-256 of the patched file, separated by a tab.
pub const LOCK: &str = include_str!("one-ota-patch.lock");

/// The line that the patch adds to each launcher file.
pub const MARKER: &str = "// ferrobase-ota-patch 1";

/// The file of the patch in the app, as `pnpm-workspace.yaml` names it.
pub const PATCH_FILE: &str = "patches/one@2.24.0.patch";

/// The two launcher files of One, relative to One's package root.
pub const LAUNCHERS: [&str; 2] =
    ["ios/Nitro/OneUpdatesLauncher.swift", "android/src/main/java/com/margelo/nitro/one/OneUpdatesLauncher.kt"];

/// The text of the warning for `react-native-worklets` below 0.14 (facts file, N3).
const WORKLETS_ADVICE: &str = "update react-native-worklets to 0.14 or later (and react-native-reanimated to 4.8 or later)";

/// An error of the patch.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PatchError {
    /// The installed One is another version.
    #[error("the installed one is {found}; this ferrobase has the patch of one {ONE_VERSION} only")]
    UnsupportedVersion {
        /// The version that the app has.
        found: String,
    },
    /// The app has no installed One, so `ota patch` has nothing to patch.
    #[error("the app {app} has no installed one: add one {ONE_VERSION} to the app and run pnpm install first")]
    NotInstalled {
        /// The app directory.
        app: PathBuf,
    },
    /// The installed One does not have the patch.
    #[error("{reason}")]
    Missing {
        /// The file and the command to run.
        reason: String,
    },
    /// The package of One (or of another package) cannot be read: the code and the message of `ferrobase_build`.
    #[error("{0}")]
    Package(ferrobase_build::BuildError),
    /// A file operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// What the command did.
        action: &'static str,
        /// The path.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

impl PatchError {
    /// The stable code of the error (spec section 16).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            PatchError::UnsupportedVersion { .. } => "unsupported_version",
            PatchError::NotInstalled { .. } => "package_missing",
            PatchError::Missing { .. } => "ota_patch_missing",
            PatchError::Package(error) => error.code(),
            PatchError::Io { .. } => "io_error",
        }
    }
}

/// The files of the lock: (path in One's package, published SHA-256, patched SHA-256).
fn lock_entries() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    LOCK.lines().skip(1).filter_map(|line| {
        let mut fields = line.split('\t');
        Some((fields.next()?, fields.next()?, fields.next()?))
    })
}

/// The One that the app finds.
fn installed_one(app: &Path) -> Result<Option<ferrobase_build::InstalledPackage>, PatchError> {
    ferrobase_build::installed_package(app, "one").map_err(PatchError::Package)
}

/// Writes `<app>/patches/one@2.24.0.patch` (only when its bytes differ) and gives its path.
///
/// # Errors
///
/// [`PatchError::UnsupportedVersion`] when the installed One is another version; [`PatchError::NotInstalled`] when the
/// app has no One; [`PatchError::Package`] when One's `package.json` cannot be read; [`PatchError::Io`].
pub fn write_patch(app: &Path) -> Result<PathBuf, PatchError> {
    let one = installed_one(app)?.ok_or_else(|| PatchError::NotInstalled { app: app.to_path_buf() })?;
    if one.version != ONE_VERSION {
        return Err(PatchError::UnsupportedVersion { found: one.version });
    }
    let file = app.join(PATCH_FILE);
    match std::fs::read(&file) {
        Ok(bytes) if bytes == PATCH.as_bytes() => return Ok(file),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(PatchError::Io { action: "read", path: file, source }),
    }
    let dir = app.join("patches");
    std::fs::create_dir_all(&dir).map_err(|source| PatchError::Io { action: "create", path: dir.clone(), source })?;
    // A temporary file and a rename: a stopped write leaves the old file or the new one, never a part.
    let tmp = dir.join(format!(".one@{ONE_VERSION}.patch.tmp-{}", std::process::id()));
    std::fs::write(&tmp, PATCH).map_err(|source| PatchError::Io { action: "write", path: tmp.clone(), source })?;
    std::fs::rename(&tmp, &file).map_err(|source| {
        let _ = std::fs::remove_file(&tmp);
        PatchError::Io { action: "rename", path: file.clone(), source }
    })?;
    Ok(file)
}

/// Ok when One is not installed in the app (an app with no One has no launcher), or when each file of the lock has
/// the patched SHA-256 of the lock and each launcher file has the marker line.
///
/// # Errors
///
/// [`PatchError::Missing`] that names the file and the command `ferrobase ota patch --app <dir>`;
/// [`PatchError::Package`] when One's `package.json` cannot be read; [`PatchError::Io`] when a file of One cannot be
/// read for another reason than not-found.
pub fn check_installed(app: &Path) -> Result<(), PatchError> {
    let Some(one) = installed_one(app)? else { return Ok(()) };
    let fix = format!(
        "apply the launcher patch: run `ferrobase ota patch --app {}`, add its lines to pnpm-workspace.yaml and run pnpm install",
        app.display()
    );
    if one.version != ONE_VERSION {
        return Err(PatchError::Missing {
            reason: format!(
                "the installed one is {}; this ferrobase has the patch of one {ONE_VERSION} only, so the app's launcher has no patch: install one {ONE_VERSION}, then {fix}",
                one.version
            ),
        });
    }
    for (path, _, patched) in lock_entries() {
        let file = one.root.join(path);
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(PatchError::Missing { reason: format!("the installed one has no {path}: {fix}") });
            }
            Err(source) => return Err(PatchError::Io { action: "read", path: file, source }),
        };
        if LAUNCHERS.contains(&path) && !String::from_utf8_lossy(&bytes).lines().any(|line| line.trim() == MARKER) {
            return Err(PatchError::Missing {
                reason: format!("{path} of the installed one has no line `{MARKER}`: the launcher has no update patch; {fix}"),
            });
        }
        let found: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if found != patched {
            return Err(PatchError::Missing {
                reason: format!("{path} of the installed one is not the patched file (SHA-256 {found}, the patch gives {patched}): {fix}"),
            });
        }
    }
    Ok(())
}

/// The warning `worklets_reload_crash` for an app whose `react-native-worklets` is below 0.14.0 (facts file, N3): with
/// it, an in-session reload (One's `reload()`, the rollback after a fatal error) can crash the app on iOS. `None` when
/// the app has no such package or a version of 0.14.0 or later.
#[must_use]
pub fn worklets_warning(app: &Path) -> Option<String> {
    let found = match ferrobase_build::installed_package(app, "react-native-worklets") {
        Ok(None) => return None,
        Ok(Some(package)) => package.version,
        // A version that cannot be read is not known to be safe: the warning names the cause.
        Err(error) => format!("(the version cannot be read: {error})"),
    };
    if at_least_0_14(&found) {
        return None;
    }
    Some(format!(
        "warning: worklets_reload_crash: the app has react-native-worklets {found}, which frees a JSI value on Hermes's finalizer thread while a runtime is destroyed, so an in-session reload (an update's reload, or the rollback after a fatal error) can crash the app on iOS: {WORKLETS_ADVICE}\n"
    ))
}

/// Whether `version` (`<major>.<minor>.<patch>[-<pre>][+<build>]`) is 0.14.0 or later. A pre-release of 0.14.0 is
/// earlier than 0.14.0; a text that is not such a version is not.
fn at_least_0_14(version: &str) -> bool {
    let without_build = version.split_once('+').map_or(version, |(core, _)| core);
    let (core, pre) = without_build.split_once('-').map_or((without_build, false), |(core, _)| (core, true));
    let parts: Vec<Option<u64>> = core.split('.').map(|part| part.parse().ok()).collect();
    let [Some(major), Some(minor), Some(patch)] = parts[..] else { return false };
    if (major, minor, patch) == (0, 14, 0) {
        return !pre;
    }
    (major, minor, patch) >= (0, 14, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_is_of_the_version_and_lists_eleven_files() {
        assert_eq!(LOCK.lines().next(), Some(format!("one {ONE_VERSION}").as_str()));
        assert_eq!(LOCK.lines().skip(1).count(), 11);
        assert_eq!(lock_entries().count(), 11);
        for launcher in LAUNCHERS {
            assert!(lock_entries().any(|(path, _, _)| path == launcher), "{launcher}");
        }
        assert_eq!(PATCH_FILE, format!("patches/one@{ONE_VERSION}.patch"));
    }

    #[test]
    fn the_worklets_version_rule() {
        for (version, safe) in [
            ("0.13.1", false),
            ("0.13.99", false),
            ("0.14.0-rc.1", false),
            ("0.14.0", true),
            ("0.14.1", true),
            ("0.14.1+build", true),
            ("0.20.0", true),
            ("1.0.0", true),
            ("0.9.0", false),
            ("0.14", false),
            ("next", false),
        ] {
            assert_eq!(at_least_0_14(version), safe, "{version}");
        }
    }
}
