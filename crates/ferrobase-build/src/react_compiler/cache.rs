//! The cache of React Compiler on disk: one entry for each result of the compiler, so that a later build does not
//! compile a file again when it has the result for the same input.
//!
//! **The key** is a SHA-256 ([`key`]) over each value that selects the compiler's result for one file:
//! - the cache's own format ([`CACHE_FORMAT`]);
//! - the compiler: its crate and version, and the hash of the vendored copy (`VENDORED_HASH`, the record of
//!   `VENDORED.md`), so that a local change of the copy is another key, and the resolved version of each crate in
//!   the closure of its dependencies (`DEPENDENCIES`, which a build script reads from `Cargo.lock`), so that a
//!   `cargo update` of `indexmap`, `rustc-hash` or another crate of the compiler is another key;
//! - the code around it: the version of the crate's wrapper (`WRAPPER_VERSION`) and of this step
//!   ([`STEP_VERSION`]). A test of each records the hash of the source files that its version covers and fails
//!   when they change and the version does not;
//! - the options text of the build (`Build::key_text`: the options of the compiler, `jsx-in-js`, `outlining`,
//!   and `worklet-directives`), so the web build and the native build never read the entries of the other, and
//!   iOS and Android share them;
//! - `map` or `no map`;
//! - the file's name as the compiler sees it (relative to the app: its extension selects the parser, and it is
//!   the source name of the map and of the diagnostics);
//! - the text that the compiler reads (in the native build, after the pass that writes the `'worklet'`
//!   directives).
//!
//! The key holds no absolute path, time or machine name.
//!
//! **An entry** ([`Entry`]) holds the compiler's outcome exactly: the kind (compiled, unchanged, already compiled,
//! failed), the code, the compiler's map (before the step joins it to the module's id), each function that it did
//! not compile and each note, with their places, names and diagnostics, and the count of functions that opted out.
//! The step makes the report and the map of a hit with the same code as for a compile, so a build from the cache
//! gives the bytes, the id and the report of a build without it (but for the two cache counts). A failure of the
//! compiler (a parse error or a fatal result) is stored: it is a function of the key. A caught panic is not (its
//! reason has the place that the process's panic hook gives, and the port has counters for the whole process), nor
//! a compile outside the process's safe range (`LIMIT_REASON`: refused, or discarded after it ran); a
//! failure to start or to join the compiler's thread, and a map that the step cannot read, are not results of the
//! compiler and never get here. A Flow file is decided before the key (a test of its text): it is no entry.
//!
//! **The file** of a key is `<dir>/react-compiler/<first 2 hex>/<key>.json`: a line with the SHA-256 (hex) of the
//! rest, then the [`Entry`] as JSON. A file with no such check, that is not JSON of an entry, of another format or
//! of another key is a miss with no warning; the next write replaces it. Any other read error is a miss and a
//! warning. A write goes to a temporary file in the entry's directory and is renamed onto the name, so a reader
//! (also of another build at the same time) never sees part of an entry, and a build that is killed during a write
//! leaves only a temporary file (`.tmp-<pid>-…`), which is never read. The writer holds a lock on its temporary file
//! (tried, never waited on); a later write into the same directory removes a temporary file of another process that
//! has bytes and no lock, because only a dead writer leaves one so. A process never removes its own temporary files
//! (locks can be for each process). On a file system with no lock support a write goes on with no lock, and the
//! cache then removes no temporary file. A write that fails is a warning, never an error of the build.
//!
//! **The directory** is checked before the build writes anything ([`Cache::new`]), created, checked again, and
//! tagged with `CACHEDIR.TAG`. A build with React Compiler off does not touch it ([`Cache::open`]). It may be inside
//! the app root (`<app>/.cache`): each scan of an app skips a tagged directory, so no entry becomes an input of the
//! class scan or of the fingerprint.
//!
//! **Size.** Nothing removes old entries: the directory grows until the user deletes it (D9).
//!
//! **Trust.** The cache is an input of the build: who can write the directory can put any code into the build. The
//! check line finds damage, not an attack.
use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use ferrobase_react_compiler::{CompilerDiagnostic, LIMIT_REASON, Outcome, PANIC_REASON, Skipped};
use sha2::{Digest, Sha256};

use super::Setting;
use crate::diagnostic::Diagnostic;
use crate::error::BuildError;
use crate::output::{hex, put as put_field};
use crate::sources::{normalize, path_from};

/// The format of an entry file. A change of [`Entry`] or of the file's form must change this number.
pub(crate) const CACHE_FORMAT: u32 = 1;

/// The version of the code of the step that selects what an entry holds and which key a file gets:
/// `react_compiler.rs`, this file and `native/worklet_sites.rs`. The test `the_step_version_follows_the_source_of_the_step`
/// (`tests/react_compiler_cache.rs`) records the hash of these files for each version, and fails when they change and
/// this number does not.
pub(crate) const STEP_VERSION: u32 = 29;

/// The start of the name of a temporary file of a write.
const TEMP_PREFIX: &str = ".tmp-";

/// The versions of a key: see the module documentation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Versions<'a> {
    /// [`CACHE_FORMAT`].
    pub(crate) format: u32,
    /// The compiler's crate.
    pub(crate) compiler: &'a str,
    /// The compiler's version.
    pub(crate) version: &'a str,
    /// The hash of the vendored copy of the compiler.
    pub(crate) vendored: &'a str,
    /// The resolved version of each crate that the compiler's output can depend on (`Cargo.lock`).
    pub(crate) dependencies: &'a str,
    /// The version of the crate's wrapper.
    pub(crate) wrapper: u32,
    /// [`STEP_VERSION`].
    pub(crate) step: u32,
}

/// The versions of this build.
pub(crate) const VERSIONS: Versions<'static> = Versions {
    format: CACHE_FORMAT,
    compiler: ferrobase_react_compiler::COMPILER_CRATE,
    version: ferrobase_react_compiler::COMPILER_VERSION,
    vendored: ferrobase_react_compiler::VENDORED_HASH,
    dependencies: ferrobase_react_compiler::DEPENDENCIES,
    wrapper: ferrobase_react_compiler::WRAPPER_VERSION,
    step: STEP_VERSION,
};

/// The key of one compile: 64 lower-case hex characters (see the module documentation). `options` is the options
/// text of the build, `name` the file as the compiler sees it, `source` the text that the compiler reads.
pub(crate) fn key(versions: &Versions<'_>, options: &str, name: &str, map: bool, source: &str) -> String {
    let Versions { format, compiler, version, vendored, dependencies, wrapper, step } = *versions;
    let mut hasher = Sha256::new();
    for field in [
        "ferrobase react compiler cache",
        &format.to_string(),
        compiler,
        version,
        vendored,
        dependencies,
        &wrapper.to_string(),
        &step.to_string(),
        options,
        if map { "map" } else { "no map" },
        name,
        source,
    ] {
        put_field(&mut hasher, field);
    }
    hex(&hasher.finalize())
}

/// What the cache holds for one file: the compiler's outcome, with the key that it is for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// [`CACHE_FORMAT`].
    pub(crate) format: u32,
    /// The key of the entry: a file whose entry has another key is a miss.
    pub(crate) key: String,
    /// The outcome.
    pub(crate) outcome: Stored,
}

/// An [`Outcome`] of the compiler as an entry holds it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Stored {
    /// [`Outcome::Compiled`].
    Compiled {
        /// The output.
        code: String,
        /// The compiler's map (JSON).
        map: Option<String>,
        /// The functions that the compiler did not compile.
        skipped: Vec<Function>,
        /// The functions with notes.
        notes: Vec<Function>,
        /// The functions that opted out.
        opted_out: u64,
    },
    /// [`Outcome::Unchanged`].
    Unchanged {
        /// The functions that the compiler did not compile.
        skipped: Vec<Function>,
        /// The functions with notes.
        notes: Vec<Function>,
        /// The functions that opted out.
        opted_out: u64,
    },
    /// [`Outcome::AlreadyCompiled`].
    AlreadyCompiled,
    /// [`Outcome::Failed`] that is not a panic.
    Failed {
        /// Why the file failed.
        reason: String,
    },
}

/// A [`Skipped`] function as an entry holds it; each diagnostic is `(line, column, reason)`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Function {
    line: u32,
    column: u32,
    name: Option<String>,
    diagnostics: Vec<(u32, u32, String)>,
}

impl Function {
    fn of(skipped: &Skipped) -> Self {
        Self {
            line: skipped.line,
            column: skipped.column,
            name: skipped.name.clone(),
            diagnostics: skipped.diagnostics.iter().map(|d| (d.line, d.column, d.reason.clone())).collect(),
        }
    }

    fn skipped(self) -> Skipped {
        Skipped {
            line: self.line,
            column: self.column,
            name: self.name,
            diagnostics: self.diagnostics.into_iter().map(|(line, column, reason)| CompilerDiagnostic { line, column, reason }).collect(),
        }
    }
}

impl Entry {
    /// The entry of `outcome` under `key`; `None` for a panic, which is not stored.
    pub(crate) fn new(key: &str, outcome: &Outcome) -> Option<Self> {
        let functions = |list: &[Skipped]| list.iter().map(Function::of).collect::<Vec<_>>();
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let outcome = match outcome {
            Outcome::Compiled { code, map, skipped, notes, opted_out } => Stored::Compiled {
                code: code.clone(),
                map: map.clone(),
                skipped: functions(skipped),
                notes: functions(notes),
                opted_out: count(*opted_out),
            },
            Outcome::Unchanged { skipped, notes, opted_out } => {
                Stored::Unchanged { skipped: functions(skipped), notes: functions(notes), opted_out: count(*opted_out) }
            }
            Outcome::AlreadyCompiled => Stored::AlreadyCompiled,
            Outcome::Failed { reason } if reason.starts_with(PANIC_REASON) || reason.starts_with(LIMIT_REASON) => return None,
            Outcome::Failed { reason } => Stored::Failed { reason: reason.clone() },
        };
        Some(Self { format: CACHE_FORMAT, key: key.to_string(), outcome })
    }

    /// The outcome of the entry; `None` when a count does not fit this machine.
    pub(crate) fn outcome(self) -> Option<Outcome> {
        let skipped = |list: Vec<Function>| list.into_iter().map(Function::skipped).collect::<Vec<_>>();
        Some(match self.outcome {
            Stored::Compiled { code, map, skipped: s, notes, opted_out } => {
                Outcome::Compiled { code, map, skipped: skipped(s), notes: skipped(notes), opted_out: usize::try_from(opted_out).ok()? }
            }
            Stored::Unchanged { skipped: s, notes, opted_out } => {
                Outcome::Unchanged { skipped: skipped(s), notes: skipped(notes), opted_out: usize::try_from(opted_out).ok()? }
            }
            Stored::AlreadyCompiled => Outcome::AlreadyCompiled,
            Stored::Failed { reason } => Outcome::Failed { reason },
        })
    }
}

/// The text of the file of `entry`: the SHA-256 of the JSON, a line end, the JSON.
fn cache_text(entry: &Entry) -> Result<String, serde_json::Error> {
    let body = serde_json::to_string(entry)?;
    Ok(format!("{}\n{body}", hex(&Sha256::digest(body.as_bytes()))))
}

/// The entry of the file text `bytes` when it is an entry of this format for `key`.
fn read_entry(bytes: &[u8], key: &str) -> Option<Entry> {
    let text = std::str::from_utf8(bytes).ok()?;
    let (check, body) = text.split_once('\n')?;
    if check != hex(&Sha256::digest(body.as_bytes())) {
        return None;
    }
    let entry: Entry = ferrobase_json::from_str(body).ok()?;
    (entry.format == CACHE_FORMAT && entry.key == key).then_some(entry)
}

/// The cache of one build. The two bundle runs of a build share it.
#[derive(Debug)]
pub(crate) struct Cache {
    /// The cache directory, absolute.
    dir: PathBuf,
    /// The directory as the warning names it (relative to the app).
    shown: String,
    /// The first error of a read or a write.
    error: Mutex<Option<String>>,
    /// The keys that this build compiled: an entry of such a key is no hit in a later run of the build.
    compiled: Mutex<BTreeSet<String>>,
    /// A lock of a temporary file found no lock support: then the cache removes no temporary file.
    no_locks: AtomicBool,
}

impl Cache {
    /// The cache of a build with the setting `setting` and the cache directory `dir` (none for no cache): with React
    /// Compiler off there is no cache, and `dir` is not checked, created or tagged; else [`Cache::new`].
    ///
    /// # Errors
    ///
    /// The errors of [`Cache::new`].
    pub(crate) fn open(setting: Setting, dir: Option<&Path>, outputs: &[&Path], app: &Path) -> Result<Option<Arc<Self>>, BuildError> {
        match (setting, dir) {
            (Setting::On, Some(dir)) => Ok(Some(Arc::new(Self::new(dir, outputs, app)?))),
            (Setting::Off(_), _) | (_, None) => Ok(None),
        }
    }

    /// The cache in `dir` for the build of the app `app` (canonical) whose outputs are `outputs` (the output
    /// directory, and the source map directory when there is one). Checks the directory, creates it, checks it again
    /// and tags it ([`TAG_NAME`]), so that no scan of a build reads it ([`is_tagged`]). A directory that cannot be
    /// created or tagged is the warning `react_compiler_cache` (as a write that fails), not an error.
    ///
    /// # Errors
    ///
    /// [`BuildError::CacheDir`] when `dir` is no directory, a part of it is a file or a link to a missing target, a
    /// `..` follows a part that does not exist, or it is one of `outputs`, inside one or around one (the build
    /// replaces them as a whole), or inside the `app/`, `lib/`, `packages/`, `public/` or `node_modules/` directory
    /// of the app. The path is resolved part by part as the system does (each link is resolved before a `..` that
    /// follows it), and again after the directory is created.
    pub(crate) fn new(dir: &Path, outputs: &[&Path], app: &Path) -> Result<Self, BuildError> {
        let refuse = |reason: String| BuildError::CacheDir { path: dir.to_path_buf(), reason };
        let resolved = resolve(dir).map_err(refuse)?;
        check_place(&resolved, outputs, app).map_err(refuse)?;
        let cache = Self::at(resolved.clone(), path_from(app, &resolved));
        if let Err(error) = std::fs::create_dir_all(&resolved) {
            cache.record(format!("cannot create {}: {error}", cache.shown));
            return Ok(cache);
        }
        // A link that took the place of a part between the check and the creation.
        let created = resolved.canonicalize().map_err(|error| refuse(format!("cannot read it after the build created it: {error}")))?;
        if created != resolved {
            return Err(refuse(format!("it is {} after the build created it", path_from(app, &created))));
        }
        check_place(&created, outputs, app).map_err(refuse)?;
        if let Err(error) = write_tag(&created) {
            cache.record(format!("cannot write {}/{TAG_NAME}: {error}", cache.shown));
        }
        Ok(cache)
    }

    /// The cache in `dir` (absolute), with no check; `shown` names it in the warning.
    pub(crate) fn at(dir: PathBuf, shown: String) -> Self {
        Self { dir, shown, error: Mutex::default(), compiled: Mutex::default(), no_locks: AtomicBool::new(false) }
    }

    /// The file of `key`.
    pub(crate) fn file(&self, key: &str) -> PathBuf {
        self.dir.join("react-compiler").join(key.get(..2).unwrap_or("00")).join(format!("{key}.json"))
    }

    /// The name of the file of `key` in a message: from the app, as the user gave the directory.
    fn shown_file(&self, key: &str) -> String {
        format!("{}/react-compiler/{}/{key}.json", self.shown, key.get(..2).unwrap_or("00"))
    }

    /// Records `error` when it is the first.
    fn record(&self, error: String) {
        self.error.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(error);
    }

    /// The entry of `key`, or `None`: see the module documentation.
    pub(crate) fn get(&self, key: &str) -> Option<Entry> {
        match std::fs::read(self.file(key)) {
            Ok(bytes) => read_entry(&bytes, key),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                self.record(format!("cannot read {}: {error}", self.shown_file(key)));
                None
            }
        }
    }

    /// Writes `entry`; an error is recorded for the warning.
    pub(crate) fn put(&self, entry: &Entry) {
        self.put_with(entry, std::fs::File::try_lock, Write::write_all);
    }

    /// [`Cache::put`] with `lock` as the lock of the temporary file and `write` as the write of the bytes into it (a
    /// test gives a lock with no support, or a write that fails).
    pub(crate) fn put_with(
        &self,
        entry: &Entry,
        lock: impl FnOnce(&std::fs::File) -> Result<(), std::fs::TryLockError>,
        write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
    ) {
        let path = self.file(&entry.key);
        let result = (|| {
            let text = cache_text(entry).map_err(std::io::Error::other)?;
            let dir = path.parent().unwrap_or(&self.dir);
            std::fs::create_dir_all(dir)?;
            if !self.no_locks.load(Ordering::Relaxed) {
                remove_leftovers(dir);
            }
            let mut temp = tempfile::Builder::new().prefix(&own_temp_prefix()).tempfile_in(dir)?;
            // The lock tells `remove_leftovers` of another build that this file is in use. Only a file with bytes is
            // locked by another, so this lock is free; it is tried, never waited on. With no lock support, the write
            // goes on unlocked, and this cache removes no temporary file after it: an unlocked file can be a live one.
            match lock(temp.as_file()) {
                Ok(()) => {}
                Err(std::fs::TryLockError::Error(error)) if has_no_lock_support(&error) => self.no_locks.store(true, Ordering::Relaxed),
                Err(error) => return Err(std::io::Error::other(error.to_string())),
            }
            write(temp.as_file_mut(), text.as_bytes())?;
            temp.persist(&path).map_err(|error| error.error)?;
            Ok::<(), std::io::Error>(())
        })();
        if let Err(error) = result {
            self.record(format!("cannot write {}: {error}", self.shown_file(&entry.key)));
        }
    }

    /// Notes that this build compiled the file of `key`.
    pub(crate) fn compiled(&self, key: &str) {
        self.compiled.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_string());
    }

    /// Whether the entry of `key` is from before this build: this build did not compile its file.
    pub(crate) fn is_from_before(&self, key: &str) -> bool {
        !self.compiled.lock().unwrap_or_else(PoisonError::into_inner).contains(key)
    }

    /// The first error of a read or a write, as the warning `react_compiler_cache`.
    pub(crate) fn warning(&self) -> Option<Diagnostic> {
        let error = self.error.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
        Some(Diagnostic::new(
            "react_compiler_cache",
            format!("the React Compiler cache does not work, so the build compiles the files that it cannot read or write: {error}"),
        ))
    }
}

/// The reason why the cache may not be at `dir` (resolved), if any: see [`Cache::new`].
fn check_place(dir: &Path, outputs: &[&Path], app: &Path) -> Result<(), String> {
    if app.starts_with(dir) {
        return Err("it is the app directory or around it".into());
    }
    for output in outputs {
        // An output that cannot be resolved was refused by the checks of the output before.
        let absolute = std::path::absolute(output).unwrap_or_else(|_| output.to_path_buf());
        let output = resolve(output).unwrap_or_else(|_| normalize(&absolute));
        if dir.starts_with(&output) || output.starts_with(dir) {
            return Err(format!(
                "it is {} or is inside it or around it; the build replaces that directory as a whole, so the cache must be outside",
                path_from(app, &output)
            ));
        }
    }
    for source in ["app", "lib", "packages", "public", "node_modules"] {
        let raw = app.join(source);
        let canonical = raw.canonicalize().unwrap_or_else(|_| raw.clone());
        if dir.starts_with(&raw) || dir.starts_with(&canonical) {
            return Err(format!("it is inside the {source}/ directory of the app, which holds sources"));
        }
    }
    Ok(())
}

/// `path` as the system finds it: absolute, each part that exists with its links resolved and with its name on disk
/// (on a file system that ignores case, the case of the name on disk), a `..` applied to the resolved part before it
/// (so `l/..` with `l` a link is the parent of the link's target), and the parts that do not exist added as they are.
///
/// # Errors
///
/// The reason when the working directory cannot be read, a part that exists is a file (or the last part is one), a
/// part is a link to a missing target (the directory would be made where the link points), a `..` follows a part
/// that does not exist, or a part cannot be read.
fn resolve(path: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    let absolute = std::path::absolute(path).map_err(|error| format!("cannot read the working directory: {error}"))?;
    let mut resolved = PathBuf::new();
    // The first part that does not exist; after it, nothing more is read.
    let mut missing = false;
    let parts: Vec<Component<'_>> = absolute.components().collect();
    for (n, part) in parts.iter().enumerate() {
        let last = n + 1 == parts.len();
        match part {
            Component::Prefix(_) | Component::RootDir => resolved.push(part.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir if missing => {
                return Err(format!("a .. follows {}, which does not exist", resolved.display()));
            }
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) if missing => resolved.push(name),
            Component::Normal(name) => {
                let next = resolved.join(name);
                match std::fs::symlink_metadata(&next) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        missing = true;
                        resolved = next;
                    }
                    Err(error) => return Err(format!("cannot read {}: {error}", next.display())),
                    Ok(meta) if meta.file_type().is_symlink() => {
                        resolved = next.canonicalize().map_err(|error| {
                            format!(
                                "{} is a link to a missing target ({error}); the build would create the directory where it points",
                                next.display()
                            )
                        })?;
                        if !resolved.is_dir() {
                            return Err(format!("{} is a link to a file, not to a directory", next.display()));
                        }
                    }
                    // The name on disk: on a file system that ignores case, `APP` is the directory `app`.
                    Ok(meta) if meta.is_dir() => {
                        resolved = next.canonicalize().map_err(|error| format!("cannot read {}: {error}", next.display()))?;
                    }
                    Ok(_) if last => return Err("it is a file, not a directory".into()),
                    Ok(_) => return Err(format!("a part of it, {}, is a file", next.display())),
                }
            }
        }
    }
    Ok(resolved)
}

/// The name of the file that tags the cache directory: the Cache Directory Tagging Specification
/// (<https://bford.info/cachedir/>). Each scan of an app (the class scan of Tailwind and uniwind, the fingerprint)
/// skips a tagged directory, so an entry, which holds the code of an older text of a file, never becomes an input
/// of a build, wherever the cache directory is.
pub(crate) const TAG_NAME: &str = "CACHEDIR.TAG";

/// The start of the tag file that the specification sets.
const TAG_SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// The text of the tag file.
const TAG_TEXT: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
# This file is a cache directory tag created by Ferrobase.\n\
# For information about cache directory tags, see: https://bford.info/cachedir/\n";

/// Writes the tag file ([`TAG_NAME`]) in `dir` when `dir` holds none. Each cache directory that Ferrobase makes gets
/// it ([`crate::walk::tag_cache_dir`]).
pub(crate) fn write_tag(dir: &Path) -> std::io::Result<()> {
    if is_tagged(dir) { Ok(()) } else { std::fs::write(dir.join(TAG_NAME), TAG_TEXT) }
}

/// Whether `dir` holds a tag file of the specification ([`TAG_NAME`]): a cache directory that no scan reads.
pub(crate) fn is_tagged(dir: &Path) -> bool {
    use std::io::Read;
    let mut start = [0_u8; 43];
    std::fs::File::open(dir.join(TAG_NAME)).and_then(|mut file| file.read_exact(&mut start)).is_ok_and(|()| &start == TAG_SIGNATURE)
}

/// The start of the name of a temporary file of this process: [`TEMP_PREFIX`], the process id and `-`.
fn own_temp_prefix() -> String {
    format!("{TEMP_PREFIX}{}-", std::process::id())
}

/// Whether the lock error `error` tells that the file system has no lock support (`EOPNOTSUPP`, `ENOTSUP`, `ENOLCK`,
/// or a system with no locks).
fn has_no_lock_support(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error().is_some_and(|code| [libc::EOPNOTSUPP, libc::ENOTSUP, libc::ENOLCK].contains(&code)) {
        return true;
    }
    error.kind() == std::io::ErrorKind::Unsupported
}

/// Removes the temporary files that killed writes left in `dir`. A writer locks its temporary file before it writes
/// a byte and holds the lock until the rename; the system drops the lock when the writer's process ends. So a
/// temporary file that has bytes and that no one locks is a write that stopped: no writer uses it. An empty one can
/// be a writer between the creation and the lock, and stays. The lock is only tried (`try_lock`), never waited on.
/// A file of this process stays too ([`own_temp_prefix`]): where locks are for each process (Linux NFS emulates
/// `flock` with `fcntl` locks), the live write of another thread of this process does not stop its `try_lock`.
fn remove_leftovers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let own = own_temp_prefix();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(TEMP_PREFIX) || name.starts_with(&own) {
            continue;
        }
        let path = entry.path();
        let Ok(file) = std::fs::File::open(&path) else { continue };
        if file.metadata().is_ok_and(|meta| meta.is_file() && meta.len() > 0) && file.try_lock().is_ok() {
            // After a rename by its writer the name is gone, and this removes nothing.
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use ferrobase_react_compiler::{CompilerDiagnostic, Outcome, PANIC_REASON, Skipped};

    use super::*;
    use crate::react_compiler::Build;

    fn test_cache(dir: &Path) -> Cache {
        Cache::at(dir.to_path_buf(), "cache".into())
    }

    fn some_key(source: &str) -> String {
        key(&VERSIONS, "o", "app/a.tsx", false, source)
    }

    fn function(line: u32, reason: &str) -> Skipped {
        Skipped {
            line,
            column: 2,
            name: Some("F".into()),
            diagnostics: vec![CompilerDiagnostic { line, column: 3, reason: reason.into() }],
        }
    }

    fn compiled() -> Outcome {
        Outcome::Compiled {
            code: "y".into(),
            map: Some("{\"version\":3}".into()),
            skipped: vec![function(1, "r")],
            notes: vec![function(4, "n")],
            opted_out: 2,
        }
    }

    #[test]
    fn the_key_changes_with_each_field_and_has_no_other_input() {
        let base = key(&VERSIONS, "mode=infer", "app/a.tsx", false, "x");
        assert_eq!(base, key(&VERSIONS, "mode=infer", "app/a.tsx", false, "x"));
        assert_eq!(base.len(), 64);
        assert!(base.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        let versions = [
            Versions { format: VERSIONS.format + 1, ..VERSIONS },
            Versions { compiler: "other_compiler", ..VERSIONS },
            Versions { version: "0.159.0", ..VERSIONS },
            Versions { vendored: "0", ..VERSIONS },
            Versions { dependencies: "indexmap 0.0.0\n", ..VERSIONS },
            Versions { wrapper: VERSIONS.wrapper + 1, ..VERSIONS },
            Versions { step: VERSIONS.step + 1, ..VERSIONS },
        ];
        let mut others: Vec<String> = versions.iter().map(|v| key(v, "mode=infer", "app/a.tsx", false, "x")).collect();
        others.extend([
            key(&VERSIONS, "mode=all", "app/a.tsx", false, "x"),
            key(&VERSIONS, "mode=infer", "app/b.tsx", false, "x"),
            key(&VERSIONS, "mode=infer", "app/a.tsx", true, "x"),
            key(&VERSIONS, "mode=infer", "app/a.tsx", false, "y"),
        ]);
        for other in others {
            assert_ne!(base, other);
        }
        // Two fields cannot run together: ("ab", "c") is not ("a", "bc").
        assert_ne!(key(&VERSIONS, "ab", "c", false, "x"), key(&VERSIONS, "a", "bc", false, "x"));
        // The web and the native options give two keys, as the options of outlining. Both builds write the worklet
        // directives.
        let web = Build::Web.key_text();
        let native = Build::Native.key_text();
        assert_ne!(web, native);
        assert!(web.contains("jsx-in-js=on") && web.contains("outlining=on") && web.contains("worklet-directives=on"), "{web}");
        assert!(
            native.contains("jsx-in-js=on") && native.contains("outlining=off") && native.contains("worklet-directives=on"),
            "{native}"
        );
        assert_ne!(key(&VERSIONS, &web, "app/a.tsx", false, "x"), key(&VERSIONS, &native, "app/a.tsx", false, "x"));
        // The native dev build has its own entries.
        let native_dev = Build::NativeDev.key_text();
        assert_eq!(native_dev, format!("{native} build=native-dev"));
        assert_ne!(key(&VERSIONS, &native, "app/a.tsx", false, "x"), key(&VERSIONS, &native_dev, "app/a.tsx", false, "x"));
        // The key holds the true values of this build.
        assert_eq!(VERSIONS.compiler, ferrobase_react_compiler::COMPILER_CRATE);
        assert_eq!(VERSIONS.version, ferrobase_react_compiler::COMPILER_VERSION);
        assert_eq!(VERSIONS.vendored, ferrobase_react_compiler::VENDORED_HASH);
        assert_eq!(VERSIONS.dependencies, ferrobase_react_compiler::DEPENDENCIES);
        assert_eq!(VERSIONS.wrapper, ferrobase_react_compiler::WRAPPER_VERSION);
        assert_eq!((VERSIONS.format, VERSIONS.step), (CACHE_FORMAT, STEP_VERSION));
    }

    #[test]
    fn each_outcome_comes_back_as_it_was() {
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        let outcomes = [
            compiled(),
            Outcome::Compiled { code: "y".into(), map: None, skipped: vec![], notes: vec![], opted_out: 0 },
            Outcome::Unchanged { skipped: vec![function(1, "r"), Skipped { name: None, ..function(0, "s") }], notes: vec![], opted_out: 1 },
            Outcome::AlreadyCompiled,
            Outcome::Failed { reason: "cannot parse: line 1, column 8: x".into() },
        ];
        for (n, outcome) in outcomes.into_iter().enumerate() {
            let k = some_key(&n.to_string());
            assert_eq!(cache.get(&k), None);
            let entry = Entry::new(&k, &outcome).unwrap_or_else(|| panic!("{outcome:?} is not stored"));
            cache.put(&entry);
            let back = cache.get(&k).unwrap_or_else(|| panic!("{outcome:?} did not come back"));
            assert_eq!(back, entry);
            assert_eq!(back.outcome(), Some(outcome));
        }
        assert!(cache.warning().is_none(), "{:?}", cache.warning());
    }

    /// A caught panic is not a function of the file alone (the process's panic hook gives its place, and the port
    /// has counters for the whole process), so it is not stored.
    #[test]
    fn a_panic_is_not_stored() {
        let panic = Outcome::Failed { reason: format!("{PANIC_REASON}index out of bounds (at x.rs:1)") };
        assert_eq!(Entry::new(&some_key("x"), &panic), None);
    }

    /// A compile outside the safe range of the process did not run, or its result was discarded: it is no result of
    /// the compiler.
    #[test]
    fn an_outcome_outside_the_safe_range_is_not_stored() {
        let refused = Outcome::Failed { reason: format!("{}restart the process", ferrobase_react_compiler::LIMIT_REASON) };
        assert_eq!(Entry::new(&some_key("x"), &refused), None);
    }

    #[test]
    fn a_damaged_or_foreign_entry_is_a_miss_with_no_error() {
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        cache.put(&entry);
        let file = cache.file(&k);
        assert_eq!(file, dir.path().join("react-compiler").join(&k[..2]).join(format!("{k}.json")));
        let good = std::fs::read(&file).unwrap();
        // A body with the right check line in front.
        let with_check = |body: &str| format!("{}\n{body}", crate::output::hex(&sha2::Sha256::digest(body.as_bytes())));
        let older = serde_json::to_string(&Entry { format: CACHE_FORMAT - 1, ..entry.clone() }).unwrap();
        let foreign = serde_json::to_string(&Entry { key: "0".repeat(64), ..entry.clone() }).unwrap();
        let body = serde_json::to_string(&entry).unwrap();
        let mut flipped = good.clone();
        let last = flipped.len() - 3;
        flipped[last] ^= 1;
        let damaged: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("cut", good[..good.len() / 2].to_vec()),
            ("no body", good[..65].to_vec()),
            ("one byte changed", flipped),
            ("not UTF-8", vec![0xff, 0xfe, 0x00]),
            ("JSON with no check line", body.clone().into_bytes()),
            ("an older format", with_check(&older).into_bytes()),
            ("another key", with_check(&foreign).into_bytes()),
            ("a foreign JSON", with_check(r#"{"format":1}"#).into_bytes()),
            ("an unknown field", with_check(&body.replacen('{', "{\"extra\":1,", 1)).into_bytes()),
        ];
        for (what, bytes) in damaged {
            std::fs::write(&file, &bytes).unwrap();
            assert_eq!(cache.get(&k), None, "{what}");
        }
        assert!(cache.warning().is_none(), "{:?}", cache.warning());
        // The next write replaces it.
        cache.put(&entry);
        assert_eq!(cache.get(&k), Some(entry));
        assert_eq!(std::fs::read(&file).unwrap(), good);
    }

    /// A file that cannot be read (not a file, or no read permission) is a miss, and its error is the warning.
    #[test]
    fn a_read_error_is_a_miss_and_a_warning() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        // A directory at the entry's name: a read error for each user, also root.
        let other = some_key("y");
        std::fs::create_dir_all(cache.file(&other)).unwrap();
        assert_eq!(cache.get(&other), None);
        let warning = cache.warning().expect("a read error is a warning");
        assert_eq!(warning.code, "react_compiler_cache");
        assert!(warning.message.contains("cannot read") && warning.message.contains("cache/react-compiler/"), "{}", warning.message);
        assert!(!warning.message.contains(&dir.path().display().to_string()), "an absolute path: {}", warning.message);
        // No read permission: a fault only for a user without the privilege to read any file.
        let k = some_key("x");
        cache.put(&Entry::new(&k, &compiled()).unwrap());
        std::fs::set_permissions(cache.file(&k), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(cache.file(&k)).is_ok() {
            eprintln!("SKIPPED (part): a file with mode 000 is readable for this user (root), so no read error can be made by mode");
        } else {
            assert_eq!(cache.get(&k), None);
        }
        std::fs::set_permissions(cache.file(&k), std::fs::Permissions::from_mode(0o644)).unwrap();
        // Only the first error is the warning.
        assert!(cache.warning().is_some_and(|w| w.message == warning.message));
    }

    /// A write that fails in the middle (a full disk) leaves no entry and no temporary file, and is a warning; a
    /// read-only directory is a warning too. The cache never returns the error.
    #[test]
    fn a_write_that_fails_leaves_no_entry_and_is_a_warning() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        cache.put_with(&entry, std::fs::File::try_lock, |file, bytes| {
            file.write_all(&bytes[..bytes.len() / 2])?;
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        });
        assert_eq!(cache.get(&k), None);
        let parent = cache.file(&k).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0, "a file stayed in {}", parent.display());
        let warning = cache.warning().expect("a failed write is a warning");
        assert_eq!(warning.code, "react_compiler_cache");
        assert!(warning.message.contains("cannot write"), "{}", warning.message);

        let read_only = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(read_only.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::create_dir(read_only.path().join("probe")).is_ok() {
            eprintln!("SKIPPED (part): this user (root) can write a directory with mode 555, so it is not read-only");
            return;
        }
        let cache = test_cache(read_only.path());
        cache.put(&entry);
        std::fs::set_permissions(read_only.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(cache.get(&k), None);
        assert!(cache.warning().is_some_and(|w| w.message.contains("cannot write")), "{:?}", cache.warning());
    }

    /// Two builds that write the same entry at the same time, while a third reads it: each read gets the whole
    /// entry, never part of one, and nothing is an error. Each write goes to a temporary file of its own and is
    /// renamed onto the entry's name.
    #[test]
    fn writers_and_a_reader_of_one_entry_at_the_same_time_see_whole_entries() {
        let dir = ferrobase_testlog::private_tempdir();
        let k = some_key("x");
        let big = Outcome::Compiled { code: "x".repeat(1 << 20), map: None, skipped: vec![], notes: vec![], opted_out: 0 };
        let entry = Entry::new(&k, &big).unwrap();
        let start = std::sync::Barrier::new(3);
        let (one, two, reader) = (test_cache(dir.path()), test_cache(dir.path()), test_cache(dir.path()));
        // The entry is there before: a write replaces it with no moment in which the name holds part of a file.
        one.put(&entry);
        let seen = std::thread::scope(|scope| {
            for writer in [&one, &two] {
                let (start, entry) = (&start, &entry);
                ferrobase_spawn::spawn_scoped(scope, move || {
                    start.wait();
                    for _ in 0..50 {
                        writer.put(entry);
                    }
                });
            }
            let read = ferrobase_spawn::spawn_scoped(scope, || {
                start.wait();
                (0..200).map(|_| reader.get(&k)).collect::<Vec<_>>()
            });
            read.join().unwrap()
        });
        let whole = seen.iter().filter(|got| got.as_ref() == Some(&entry)).count();
        assert_eq!(whole, seen.len(), "a read during a write did not get the whole entry");
        for cache in [&one, &two, &reader] {
            assert!(cache.warning().is_none(), "{:?}", cache.warning());
        }
        let parent = one.file(&k).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1, "a temporary file stayed");
    }

    /// A build that is killed while it writes leaves its temporary file, never a part of an entry: the entry's name
    /// gets the file only by the rename after the whole write. The temporary file is no entry, and the next write into
    /// its directory removes it. The temporary file of a live writer (locked) stays, and so does an empty one (a
    /// writer between the creation and the lock).
    #[test]
    fn the_temporary_file_of_a_killed_write_is_no_entry_and_a_later_write_removes_it() {
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        let parent = cache.file(&k).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&parent).unwrap();
        let text = cache_text(&entry).unwrap();
        let half = &text.as_bytes()[..text.len() / 2];
        // What a write that stops after half of the bytes leaves: its process is gone, so is its lock.
        let leftover = tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile_in(&parent).unwrap();
        std::fs::write(leftover.path(), half).unwrap();
        let (_, leftover) = leftover.keep().unwrap();
        // A live writer of another build: it holds the lock on its own open file.
        let live = tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile_in(&parent).unwrap();
        std::fs::write(live.path(), half).unwrap();
        live.as_file().try_lock().unwrap();
        // A writer that has created its file and not yet locked it.
        let (_, empty) = tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile_in(&parent).unwrap().keep().unwrap();
        assert_eq!(cache.get(&k), None);
        cache.put(&entry);
        assert_eq!(cache.get(&k), Some(entry));
        assert!(!leftover.exists(), "the temporary file of a killed write stayed");
        assert!(live.path().is_file(), "the temporary file of a live writer was removed");
        assert!(empty.is_file(), "an empty temporary file was removed");
        assert!(cache.warning().is_none());
    }

    /// A temporary file with bytes and no lock in `dir`, named as a write of the process `pid` names it.
    fn unlocked_temp(dir: &Path, pid: u32) -> PathBuf {
        let path = dir.join(format!("{TEMP_PREFIX}{pid}-left"));
        std::fs::write(&path, "half of an entry").unwrap();
        path
    }

    /// A file system with no lock support (the lock gives `EOPNOTSUPP`, `ENOTSUP` or `ENOLCK`): the write goes on
    /// with no lock and no warning. Then no write of this cache removes a temporary file, because a writer with no
    /// lock looks like a dead one. A lock that is refused for another reason is a failed write, as before.
    #[test]
    fn with_no_lock_support_a_write_goes_on_and_no_temporary_file_is_removed() {
        for errno in [libc::EOPNOTSUPP, libc::ENOTSUP, libc::ENOLCK] {
            let dir = ferrobase_testlog::private_tempdir();
            let cache = test_cache(dir.path());
            let k = some_key("x");
            let entry = Entry::new(&k, &compiled()).unwrap();
            let no_locks = |_: &std::fs::File| Err(std::fs::TryLockError::Error(std::io::Error::from_raw_os_error(errno)));
            cache.put_with(&entry, no_locks, Write::write_all);
            assert_eq!(cache.get(&k), Some(entry.clone()), "errno {errno}");
            assert!(cache.warning().is_none(), "errno {errno}: {:?}", cache.warning());
            // A writer of another process with no lock: the next write leaves its file.
            let parent = cache.file(&k).parent().unwrap().to_path_buf();
            let other = unlocked_temp(&parent, 0);
            cache.put(&entry);
            assert!(other.is_file(), "errno {errno}: a temporary file was removed on a file system with no lock support");
        }
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        cache.put_with(&entry, |_| Err(std::fs::TryLockError::WouldBlock), Write::write_all);
        assert_eq!(cache.get(&k), None);
        assert!(cache.warning().is_some_and(|w| w.message.contains("cannot write")), "{:?}", cache.warning());
    }

    /// A process never removes a temporary file of its own: where the system's locks are for each process (Linux
    /// NFS emulates `flock` with `fcntl` locks), its own lock does not stop its own `try_lock`, so a live write of
    /// another thread would look dead. The name of a temporary file holds the process id.
    #[test]
    fn a_process_never_removes_its_own_temporary_files() {
        let dir = ferrobase_testlog::private_tempdir();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        let parent = cache.file(&k).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&parent).unwrap();
        let own = unlocked_temp(&parent, std::process::id());
        let other = unlocked_temp(&parent, 0);
        cache.put(&entry);
        assert!(own.is_file(), "a temporary file of this process was removed");
        assert!(!other.exists(), "the temporary file of a dead writer stayed");
        assert_eq!(cache.get(&k), Some(entry));
    }

    #[test]
    fn a_cache_directory_is_refused_in_the_output_the_maps_or_the_sources() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("app");
        for dir in ["app", "lib", "packages", "public", "node_modules"] {
            std::fs::create_dir_all(app.join(dir)).unwrap();
        }
        std::fs::write(app.join("package.json"), "{}").unwrap();
        let out = root.join("o/out");
        let maps = root.join("maps");
        let outputs = [out.as_path(), maps.as_path()];
        let refused = [
            out.clone(),
            out.join("x"),
            root.join("o"),
            root.clone(),
            maps.join("x"),
            app.join("app/c"),
            app.join("lib"),
            app.join("packages/c"),
            app.join("public/c"),
            app.join("node_modules/.cache"),
            app.join("package.json"),
            root.join("o/x/../out/./c"),
        ];
        for dir in refused {
            let error = Cache::new(&dir, &outputs, &app).unwrap_err();
            assert_eq!(error.code(), "cache_dir_invalid", "{}", dir.display());
        }
        for dir in [root.join("cache"), app.join(".cache"), root.join("o/cache")] {
            let cache = Cache::new(&dir, &outputs, &app).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            assert_eq!(cache.dir, dir);
            assert!(is_tagged(&dir), "{} has no tag", dir.display());
            assert!(cache.warning().is_none(), "{:?}", cache.warning());
            // A second build keeps the tag.
            Cache::new(&dir, &outputs, &app).unwrap();
            assert_eq!(std::fs::read_to_string(dir.join(TAG_NAME)).unwrap(), TAG_TEXT);
        }
    }

    /// The path is resolved as the system finds it: a link before a `..` is resolved first, a link to a missing
    /// target is refused (the directory would be made where it points), and so is a path below a file, the app
    /// directory, and a directory around the app. Nothing is created for a refused path.
    #[test]
    fn a_cache_path_through_a_link_a_file_or_the_app_is_refused_as_the_system_finds_it() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("w/app");
        std::fs::create_dir_all(app.join("app")).unwrap();
        std::fs::write(app.join("package.json"), "{}").unwrap();
        let out = root.join("w/o/out");
        std::fs::create_dir_all(out.join("sub")).unwrap();
        let outputs = [out.as_path()];
        // `l/..` is `out/`, not `w/`: the cache would be `out/c`, inside the output.
        std::os::unix::fs::symlink(out.join("sub"), root.join("w/l")).unwrap();
        // A link to a directory that the build would create inside the app's sources.
        std::os::unix::fs::symlink(app.join("app/new"), root.join("dangling")).unwrap();
        let refused = [
            (root.join("w/l/../c"), "inside the output"),
            (root.join("dangling"), "a link to a missing target"),
            (root.join("dangling/x"), "a link to a missing target"),
            (app.join("package.json/x"), "below a file"),
            (root.join("w/missing/../c"), "a .. after a missing part"),
            (app.clone(), "the app"),
            (root.join("w"), "around the app"),
        ];
        for (dir, what) in refused {
            let error = Cache::new(&dir, &outputs, &app).err().unwrap_or_else(|| panic!("{what}: {} was accepted", dir.display()));
            assert_eq!(error.code(), "cache_dir_invalid", "{what}");
        }
        assert!(!app.join("app/new").exists(), "the build made a directory in the app's sources");
        assert!(!out.join("c").exists() && !root.join("w/c").exists());
        // A link to a directory outside is resolved, and the cache is at its target.
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("w/to-real")).unwrap();
        let cache = Cache::new(&root.join("w/to-real/c"), &outputs, &app).unwrap();
        assert_eq!(cache.dir, root.join("real/c"));
    }

    /// On a file system that ignores the case of names (macOS), a path with another case is the same directory. The
    /// path is resolved to the names on disk before the check, so a path into the sources, the output or the app with
    /// another case is refused, and nothing is created.
    #[test]
    fn a_cache_path_with_another_case_is_refused_before_anything_is_created() {
        let root = ferrobase_testlog::private_tempdir();
        let root = root.path().canonicalize().unwrap();
        let app = root.join("w/app");
        std::fs::create_dir_all(app.join("app")).unwrap();
        std::fs::write(app.join("package.json"), "{}").unwrap();
        let out = root.join("w/o/out");
        std::fs::create_dir_all(&out).unwrap();
        let outputs = [out.as_path()];
        if !root.join("W").is_dir() {
            eprintln!("SKIPPED: this file system keeps names of another case apart (case-sensitive), so another case is another path");
            return;
        }
        let refused = [
            (app.join("APP/c"), "inside the app's sources"),
            (root.join("W/O/OUT/c"), "inside the output"),
            (root.join("W/App"), "the app"),
            (root.join("W"), "around the app"),
        ];
        for (dir, what) in refused {
            let error = Cache::new(&dir, &outputs, &app).err().unwrap_or_else(|| panic!("{what}: {} was accepted", dir.display()));
            assert_eq!(error.code(), "cache_dir_invalid", "{what}");
        }
        assert!(!app.join("app/c").exists(), "the build made a directory in the app's sources");
        assert!(!out.join("c").exists(), "the build made a directory in the output");
        // An allowed path with another case: the cache is at the names on disk.
        let cache = Cache::new(&root.join("W/c"), &outputs, &app).unwrap();
        assert_eq!(cache.dir, root.join("w/c"));
    }
}
