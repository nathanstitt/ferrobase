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
    /// The workspace's `patchedDependencies` has another patch for this One: pnpm applies one patch for each version.
    #[error(
        "{workspace} has the patch {existing} for {key} in patchedDependencies, and this patch is {wanted}: pnpm applies one patch for each version. Put the changes of {existing} and of this patch into one file, or remove the entry"
    )]
    Conflict {
        /// The `pnpm-workspace.yaml` or `package.json` file of the workspace root.
        workspace: PathBuf,
        /// The key of the entry (`one@2.24.0` or `one`).
        key: String,
        /// The patch file that the entry names.
        existing: String,
        /// The patch file of this command, relative to the workspace root.
        wanted: String,
    },
    /// The `pnpm-workspace.yaml` or the `package.json` of the workspace root cannot be read as pnpm reads it, so the
    /// command cannot know if it has another patch of this One.
    #[error("{path} cannot be read: {reason}. Correct the file, then run the command again")]
    Workspace {
        /// The file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The app's patch file cannot be split into file sections (`diff --git a/<path> b/<path>` to the next one), so
    /// `ota patch` cannot know which hunks are the app's own.
    #[error(
        "{path} cannot be split into the file sections of a patch: {reason}. Correct the file or remove it, then run the command again"
    )]
    Unreadable {
        /// The patch file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The `patches` directory of the app is a link to a directory out of the app.
    #[error("{path} is a link to {target}, which is out of the app: the patch is not written there")]
    OutsideApp {
        /// The `patches` path.
        path: PathBuf,
        /// What the link names.
        target: PathBuf,
    },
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
            PatchError::Conflict { .. } => "patch_conflict",
            PatchError::Workspace { .. } => "workspace_invalid",
            PatchError::Unreadable { .. } => "patch_unreadable",
            PatchError::OutsideApp { .. } => "patch_outside_app",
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

/// The largest patch file of an app that `ota patch` reads.
const MAX_PATCH_FILE: u64 = 64 * 1024 * 1024;

/// A file section of a patch: the line `diff --git a/<path> b/<path>` and the lines up to the next such line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Section<'a> {
    /// The path in One's package.
    path: &'a str,
    /// The text of the section, from its `diff --git` line.
    text: &'a str,
}

/// The path of a line `diff --git a/<path> b/<path>` (with no line end) whose two paths are the same.
fn section_path(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("diff --git a/")?;
    let half = rest.len().checked_sub(3)? / 2;
    let path = rest.get(..half)?;
    (!path.is_empty() && rest.get(half..)? == format!(" b/{path}")).then_some(path)
}

/// Whether a line before the first section is a header that pnpm and git write: a blank line, or a line of the mail
/// header and the diffstat of `git format-patch` (`From `, `From:`, `Date:`, `Subject:`, `---`, or a line that
/// starts with a space or a tab).
fn is_header_line(line: &str) -> bool {
    line.trim().is_empty() || ["From ", "From:", "Date:", "Subject:", "---", " ", "\t"].iter().any(|start| line.starts_with(start))
}

/// The file sections of a patch. Text before the first section must be header lines ([`is_header_line`]); each
/// `diff --git` line must name the same path two times.
fn sections(text: &str) -> Result<Vec<Section<'_>>, String> {
    let mut found: Vec<Section<'_>> = Vec::new();
    let mut start = None;
    let mut at = 0;
    for (number, line) in text.split_inclusive('\n').enumerate() {
        let bare = line.strip_suffix('\n').unwrap_or(line);
        if bare.starts_with("diff --git ") {
            if bare.ends_with('\r') {
                return Err(format!("line {}: the file has CRLF line ends", number + 1));
            }
            let path = section_path(bare)
                .ok_or_else(|| format!("line {} does not name one path as `diff --git a/<path> b/<path>`", number + 1))?;
            if let Some((from, before)) = start.replace((at, path)) {
                found.push(Section { path: before, text: &text[from..at] });
            }
        } else if start.is_none() && !is_header_line(bare) {
            return Err(format!("line {} is before the first `diff --git` line and is not a header", number + 1));
        }
        at += line.len();
    }
    if let Some((from, path)) = start {
        found.push(Section { path, text: &text[from..] });
    }
    Ok(found)
}

/// The sections of the embedded patch.
fn embedded_sections() -> Result<Vec<Section<'static>>, PatchError> {
    sections(PATCH).map_err(|reason| PatchError::Unreadable { path: PathBuf::from("the embedded patch of this ferrobase"), reason })
}

/// The new text of the app's patch file from its old bytes: the embedded patch, then each section of the old file
/// whose path is not a file of the embedded patch (byte for byte, in path order). Also gives the kept paths, and the
/// owned paths whose old section is not the embedded text (each one time, in path order).
fn merged(file: &Path, old: &[u8]) -> Result<(String, Vec<String>, Vec<String>), PatchError> {
    let unreadable = |reason: String| PatchError::Unreadable { path: file.to_path_buf(), reason };
    let old = std::str::from_utf8(old).map_err(|error| unreadable(format!("it is not UTF-8 ({error})")))?;
    let old = sections(old).map_err(unreadable)?;
    let embedded = embedded_sections()?;
    let owned = |path: &str| embedded.iter().find(|section| section.path == path);
    let mut kept: Vec<Section<'_>> = old.iter().copied().filter(|section| owned(section.path).is_none()).collect();
    kept.sort_by_key(|section| section.path);
    let mut replaced: Vec<String> = old
        .iter()
        .filter(|section| owned(section.path).is_some_and(|ours| ours.text != section.text))
        .map(|section| section.path.to_string())
        .collect();
    replaced.sort_unstable();
    replaced.dedup();
    // Each section ends with a line end, so the file stays a patch that pnpm applies: only the last section of the old
    // file can be without one.
    let mut text = PATCH.to_string();
    for section in &kept {
        text.push_str(section.text);
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    let mut paths: Vec<String> = kept.iter().map(|section| section.path.to_string()).collect();
    paths.dedup();
    Ok((text, paths, replaced))
}

/// The bytes of the app's patch file, or `None` when it does not exist.
fn read_patch_file(file: &Path) -> Result<Option<Vec<u8>>, PatchError> {
    use std::io::Read;
    let opened = match std::fs::File::open(file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(PatchError::Io { action: "read", path: file.to_path_buf(), source }),
    };
    let mut bytes = Vec::new();
    opened.take(MAX_PATCH_FILE + 1).read_to_end(&mut bytes).map_err(|source| PatchError::Io {
        action: "read",
        path: file.to_path_buf(),
        source,
    })?;
    if bytes.len() as u64 > MAX_PATCH_FILE {
        return Err(PatchError::Unreadable { path: file.to_path_buf(), reason: format!("it is larger than {MAX_PATCH_FILE} bytes") });
    }
    Ok(Some(bytes))
}

/// The One that the app finds.
fn installed_one(app: &Path) -> Result<Option<ferrobase_build::InstalledPackage>, PatchError> {
    ferrobase_build::installed_package(app, "one").map_err(PatchError::Package)
}

/// The patch that [`write_patch`] wrote (or found).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The patch file: `<app>/patches/one@2.24.0.patch`.
    pub file: PathBuf,
    /// The path of the patch file relative to the workspace root (the directory of `pnpm-workspace.yaml`, else the
    /// app), with `/`: the value of `patchedDependencies` in `pnpm-workspace.yaml`.
    pub entry: String,
    /// The paths of the app's own sections that the file keeps (files that the embedded patch does not change), in
    /// path order.
    pub kept: Vec<String>,
    /// The files of the embedded patch whose old section had other text, which the embedded text replaced, in path
    /// order.
    pub replaced: Vec<String>,
}

/// The nearest directory from `app` up that has a `pnpm-workspace.yaml` (pnpm's workspace root), else `app`.
fn workspace_root(app: &Path) -> PathBuf {
    app.ancestors().find(|dir| dir.join("pnpm-workspace.yaml").is_file()).unwrap_or(app).to_path_buf()
}

/// The entries of `pnpm.patchedDependencies` of a `package.json`. No such key: no entries.
fn package_patched_dependencies(text: &str) -> Result<Vec<(String, String)>, String> {
    let package: serde_json::Value = ferrobase_json::from_str(text).map_err(|error| format!("it is not JSON: {error}"))?;
    let Some(map) = package.get("pnpm").and_then(|pnpm| pnpm.get("patchedDependencies")) else { return Ok(vec![]) };
    let wrong = || "pnpm.patchedDependencies must map package names to patch files".to_string();
    map.as_object().ok_or_else(wrong)?.iter().map(|(key, value)| Ok((key.clone(), value.as_str().ok_or_else(wrong)?.to_string()))).collect()
}

/// A reader of the `patchedDependencies` entries of one file: (key, patch file), or why the file cannot be read.
type ReadEntries = fn(&str) -> Result<Vec<(String, String)>, String>;

/// `path` with each `.` part removed and each `..` part applied to the part before it, as text (as pnpm's
/// `path.resolve` does); no link is read.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The file that `path` names: its nearest directory that exists, with each link resolved, and the rest of the path
/// (which does not exist yet) as text.
fn resolved(path: &Path) -> PathBuf {
    let path = lexical(path);
    for dir in path.ancestors().skip(1) {
        if let (Ok(real), Ok(rest)) = (std::fs::canonicalize(dir), path.strip_prefix(dir)) {
            return real.join(rest);
        }
    }
    path
}

/// Refuses another patch of this One in the workspace's `patchedDependencies`: of `pnpm-workspace.yaml` and of
/// `pnpm.patchedDependencies` of `package.json`, both of the workspace root (pnpm reads both there). An entry is
/// compared by the file that it names relative to the root (`ours`), not by its text. A key is of this One when it has
/// no version, or a version or npm range that includes `ONE_VERSION` (`one@^2`; ruling after Task 18).
fn check_no_other_patch(root: &Path, entry: &str, ours: &Path) -> Result<(), PatchError> {
    let sources: [(&str, ReadEntries); 2] =
        [("pnpm-workspace.yaml", ferrobase_build::workspace_patched_dependencies), ("package.json", package_patched_dependencies)];
    for (name, read) in sources {
        let path = root.join(name);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(PatchError::Io { action: "read", path, source }),
        };
        let entries = read(&text).map_err(|reason| PatchError::Workspace { path: path.clone(), reason })?;
        let other = |value: &str| value != entry && resolved(&root.join(value)) != ours;
        for (key, existing) in entries {
            let this_one = ferrobase_build::patch_key_includes(&key, "one", ONE_VERSION)
                .map_err(|reason| PatchError::Workspace { path: path.clone(), reason })?;
            if this_one && other(&existing) {
                return Err(PatchError::Conflict { workspace: path, key, existing, wanted: entry.to_string() });
            }
        }
    }
    Ok(())
}

/// Writes `<app>/patches/one@2.24.0.patch` (only when its bytes differ) and gives it with its `patchedDependencies`
/// entry.
///
/// # Errors
///
/// [`PatchError::UnsupportedVersion`] when the installed One is another version; [`PatchError::NotInstalled`] when the
/// app has no One; [`PatchError::Package`] when One's `package.json` cannot be read; [`PatchError::Conflict`] when the
/// workspace's `patchedDependencies` names another patch of this One; [`PatchError::Workspace`] when the workspace's
/// `pnpm-workspace.yaml` or `package.json` cannot be read as pnpm reads it; [`PatchError::OutsideApp`] when `patches` is a
/// link out of the app; [`PatchError::Unreadable`] when the old patch file cannot be split into file sections;
/// [`PatchError::Io`] (also for a read-only patch file of other bytes). Nothing is written on an error.
///
/// The app's own sections of an old patch file (of files that the embedded patch does not change) are kept, after the
/// embedded patch. A section of a file of the embedded patch is replaced: an older ferrobase wrote it. `before_write`
/// gets the paths of the replaced sections (in path order) before the file is written, so that a write that fails or
/// stops does not lose the warning; it is not called when nothing is replaced.
pub fn write_patch(app: &Path, before_write: &mut dyn FnMut(&[String])) -> Result<Written, PatchError> {
    let one = installed_one(app)?.ok_or_else(|| PatchError::NotInstalled { app: app.to_path_buf() })?;
    if one.version != ONE_VERSION {
        return Err(PatchError::UnsupportedVersion { found: one.version });
    }
    let io = |action: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |source| PatchError::Io { action, path, source }
    };
    // pnpm finds the workspace root from the path as given (a member can be a link to a directory out of the
    // workspace), and resolves `..` in it as text; the files are written at the canonical path.
    let given = lexical(&std::path::absolute(app).map_err(io("read", app))?);
    let app = std::fs::canonicalize(app).map_err(io("read", app))?;
    let root = workspace_root(&given);
    let relative = given.strip_prefix(&root).unwrap_or(Path::new(""));
    let entry = relative.join(PATCH_FILE).to_string_lossy().replace('\\', "/");
    let dir = app.join("patches");
    let ours = resolved(&dir.join(format!("one@{ONE_VERSION}.patch")));
    check_no_other_patch(&root, &entry, &ours)?;
    match std::fs::canonicalize(&dir) {
        Ok(target) if !target.starts_with(&app) => return Err(PatchError::OutsideApp { path: dir, target }),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && std::fs::symlink_metadata(&dir).is_err() => {
            std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
        }
        Err(source) => return Err(PatchError::Io { action: "read", path: dir, source }),
    }
    let file = app.join(PATCH_FILE);
    let (text, kept, replaced) = match read_patch_file(&file)? {
        None => (PATCH.to_string(), vec![], vec![]),
        Some(old) => {
            let (text, kept, replaced) = merged(&file, &old)?;
            if text.as_bytes() == old.as_slice() {
                return Ok(Written { file, entry, kept, replaced: vec![] });
            }
            // A rename would replace a read-only file: the owner of the file made it so, and it is not ours to replace.
            let read_only = std::fs::metadata(&file).map_err(io("read", &file))?.permissions().readonly();
            if read_only {
                let source = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the file is read-only and has other bytes");
                return Err(PatchError::Io { action: "replace", path: file, source });
            }
            (text, kept, replaced)
        }
    };
    if !replaced.is_empty() {
        before_write(&replaced);
    }
    // A temporary file and a rename: a stopped write leaves the old file or the new one, never a part.
    let tmp = dir.join(format!(".one@{ONE_VERSION}.patch.tmp-{}", std::process::id()));
    std::fs::write(&tmp, &text).map_err(|source| {
        let _ = std::fs::remove_file(&tmp);
        PatchError::Io { action: "write", path: tmp.clone(), source }
    })?;
    std::fs::rename(&tmp, &file).map_err(|source| {
        let _ = std::fs::remove_file(&tmp);
        PatchError::Io { action: "rename", path: file.clone(), source }
    })?;
    Ok(Written { file, entry, kept, replaced })
}

/// Ok when One is not installed in the app (an app with no One has no launcher), or when each file of the embedded
/// patch has a line in the lock, each file of the lock has its patched SHA-256 and each launcher file has the marker
/// line.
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
    // Each file of the embedded patch must have a line of the lock: a file that the patch changes and the lock does not
    // name is refused, never passed. Then each line of the lock is checked, in its order (the launchers first).
    let embedded = embedded_sections()?;
    if let Some(section) = embedded.iter().find(|section| !lock_entries().any(|(locked, _, _)| locked == section.path)) {
        return Err(PatchError::Missing {
            reason: format!(
                "the lock of this ferrobase has no SHA-256 for {}, a file of its patch: this ferrobase build is faulty",
                section.path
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

    /// Task 26: the files that `--check` checks (the files of the embedded patch) are the files of the lock.
    #[test]
    fn the_lock_lists_every_file_of_the_patch() {
        use std::collections::BTreeSet;
        let patched: BTreeSet<&str> = embedded_sections().unwrap().iter().map(|section| section.path).collect();
        let locked: BTreeSet<&str> = lock_entries().map(|(path, _, _)| path).collect();
        assert_eq!(patched, locked);
        let texts: String = embedded_sections().unwrap().iter().map(|section| section.text).collect();
        assert_eq!(texts, PATCH, "the sections are the whole patch");
    }

    #[test]
    fn a_diff_line_names_one_path() {
        assert_eq!(section_path("diff --git a/x/y.ts b/x/y.ts"), Some("x/y.ts"));
        assert_eq!(section_path("diff --git a/a b c b/a b c"), Some("a b c"));
        for line in ["diff --git a/x b/y", "diff --git a/ b/", "diff --git \"a/x\" \"b/x\"", "diff --git a/xx b/x", "diff --git a/x b/x "] {
            assert_eq!(section_path(line), None, "{line}");
        }
    }

    #[test]
    fn the_sections_of_a_patch() {
        let one = "diff --git a/p b/p\n+x\n";
        let two = "diff --git a/q b/q\n+y";
        let text = format!("\n{one}{two}");
        let found = sections(&text).unwrap();
        assert_eq!(found, [Section { path: "p", text: one }, Section { path: "q", text: two }]);
        assert_eq!(sections("").unwrap(), []);
        assert!(sections("x\ndiff --git a/p b/p\n").unwrap_err().contains("line 1"));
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
