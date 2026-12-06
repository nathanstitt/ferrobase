//! The cache of React Compiler on disk: one entry for each result of the compiler, so that a later build does not
//! compile a file again when it has the result for the same input.
//!
//! **The key** is a SHA-256 ([`key`]) over each value that selects the compiler's result for one file:
//! - the cache's own format ([`CACHE_FORMAT`]);
//! - the compiler: its crate and version, and the hash of the vendored copy (`VENDORED_HASH`, the record of
//!   `VENDORED.md`), so that a local change of the copy is another key;
//! - the code around it: the version of the crate's wrapper (`WRAPPER_VERSION`) and of this step
//!   ([`STEP_VERSION`]). A test of each records the hash of the source files that its version covers and fails
//!   when they change and the version does not;
//! - the options text of the build ([`Build::key_text`]: the options of the compiler, `jsx-in-js`, `outlining`,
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
//! reason has the place that the process's panic hook gives, and the port has counters for the whole process); a
//! failure to start or to join the compiler's thread, and a map that the step cannot read, are not results of the
//! compiler and never get here. A Flow file is decided before the key (a test of its text): it is no entry.
//!
//! **The file** of a key is `<dir>/react-compiler/<first 2 hex>/<key>.json`: a line with the SHA-256 (hex) of the
//! rest, then the [`Entry`] as JSON. A file with no such check, that is not JSON of an entry, of another format or
//! of another key is a miss with no warning; the next write replaces it. Any other read error is a miss and a
//! warning. A write goes to a temporary file in the entry's directory and is renamed onto the name, so a reader
//! (also of another build at the same time) never sees part of an entry, and a build that is killed during a write
//! leaves only a temporary file (`.tmp-…`), which is never read. A write that fails is a warning, never an error of
//! the build. Nothing locks a file.
//!
//! **Size.** Nothing removes old entries: the directory grows until the user deletes it (D9).
//!
//! **Trust.** The cache is an input of the build: who can write the directory can change the output. The check line
//! finds damage, not an attack.
use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use ferrobase_react_compiler::{CompilerDiagnostic, Outcome, PANIC_REASON, Skipped};
use sha2::{Digest, Sha256};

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
pub(crate) const STEP_VERSION: u32 = 1;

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
    wrapper: ferrobase_react_compiler::WRAPPER_VERSION,
    step: STEP_VERSION,
};

/// The key of one compile: 64 lower-case hex characters (see the module documentation). `options` is the options
/// text of the build, `name` the file as the compiler sees it, `source` the text that the compiler reads.
pub(crate) fn key(versions: &Versions<'_>, options: &str, name: &str, map: bool, source: &str) -> String {
    let Versions { format, compiler, version, vendored, wrapper, step } = *versions;
    let mut hasher = Sha256::new();
    for field in [
        "ferrobase react compiler cache",
        &format.to_string(),
        compiler,
        version,
        vendored,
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
            Outcome::Failed { reason } if reason.starts_with(PANIC_REASON) => return None,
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
    let entry: Entry = serde_json::from_str(body).ok()?;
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
}

impl Cache {
    /// The cache in `dir` for the build of the app `app` (canonical) whose outputs are `outputs` (the output
    /// directory, and the source map directory when there is one). Checks the directory, and does not create it.
    ///
    /// # Errors
    ///
    /// [`BuildError::CacheDir`] when `dir` exists and is no directory, or it is one of `outputs`, inside one or
    /// around one (the build replaces them as a whole), or inside the `app/`, `lib/`, `packages/`, `public/` or
    /// `node_modules/` directory of the app. The paths are compared absolute, with `.` and `..` removed and the links
    /// of the parts that exist resolved. [`BuildError::Io`] when the working directory cannot be read.
    pub(crate) fn new(dir: &Path, outputs: &[&Path], app: &Path) -> Result<Self, BuildError> {
        let resolved = resolve(dir)?;
        let refuse = |reason: String| BuildError::CacheDir { path: dir.to_path_buf(), reason };
        if std::fs::metadata(&resolved).is_ok_and(|meta| !meta.is_dir()) {
            return Err(refuse("it is a file, not a directory".into()));
        }
        for output in outputs {
            let output = resolve(output)?;
            if resolved.starts_with(&output) || output.starts_with(&resolved) {
                return Err(refuse(format!(
                    "it is {} or is inside it or around it; the build replaces that directory as a whole, so the cache must be outside",
                    path_from(app, &output)
                )));
            }
        }
        for source in ["app", "lib", "packages", "public", "node_modules"] {
            let raw = app.join(source);
            let canonical = raw.canonicalize().unwrap_or_else(|_| raw.clone());
            if resolved.starts_with(&raw) || resolved.starts_with(&canonical) {
                return Err(refuse(format!("it is inside the {source}/ directory of the app, which holds sources")));
            }
        }
        let shown = path_from(app, &resolved);
        Ok(Self::at(resolved, shown))
    }

    /// The cache in `dir` (absolute), with no check; `shown` names it in the warning.
    pub(crate) fn at(dir: PathBuf, shown: String) -> Self {
        Self { dir, shown, error: Mutex::default(), compiled: Mutex::default() }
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
        self.put_with(entry, Write::write_all);
    }

    /// [`Cache::put`] with `write` as the write of the bytes into the temporary file (a test gives a write that
    /// fails).
    pub(crate) fn put_with(&self, entry: &Entry, write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>) {
        let path = self.file(&entry.key);
        let result = (|| {
            let text = cache_text(entry).map_err(std::io::Error::other)?;
            let dir = path.parent().unwrap_or(&self.dir);
            std::fs::create_dir_all(dir)?;
            let mut temp = tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile_in(dir)?;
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

/// `path` as an absolute path with `.` and `..` removed and the links of its parts that exist resolved.
///
/// # Errors
///
/// [`BuildError::Io`] when the working directory cannot be read.
fn resolve(path: &Path) -> Result<PathBuf, BuildError> {
    let absolute = normalize(&std::path::absolute(path).map_err(crate::error::io("read", path))?);
    let mut existing = absolute.clone();
    let mut missing = Vec::new();
    while existing.canonicalize().is_err() {
        match existing.file_name().map(std::ffi::OsStr::to_os_string) {
            Some(part) => missing.push(part),
            None => return Ok(absolute),
        }
        existing.pop();
    }
    let mut resolved = existing.canonicalize().map_err(crate::error::io("read", &existing))?;
    resolved.extend(missing.iter().rev());
    Ok(resolved)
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
        // The web and the native options give two keys, as the options of the native directive pass.
        let web = Build::Web.key_text();
        let native = Build::Native.key_text();
        assert_ne!(web, native);
        assert!(web.contains("jsx-in-js=off") && web.contains("outlining=on") && web.contains("worklet-directives=off"), "{web}");
        assert!(
            native.contains("jsx-in-js=on") && native.contains("outlining=off") && native.contains("worklet-directives=on"),
            "{native}"
        );
        assert_ne!(key(&VERSIONS, &web, "app/a.tsx", false, "x"), key(&VERSIONS, &native, "app/a.tsx", false, "x"));
        // The key holds the true values of this build.
        assert_eq!(VERSIONS.compiler, ferrobase_react_compiler::COMPILER_CRATE);
        assert_eq!(VERSIONS.version, ferrobase_react_compiler::COMPILER_VERSION);
        assert_eq!(VERSIONS.vendored, ferrobase_react_compiler::VENDORED_HASH);
        assert_eq!(VERSIONS.wrapper, ferrobase_react_compiler::WRAPPER_VERSION);
        assert_eq!((VERSIONS.format, VERSIONS.step), (CACHE_FORMAT, STEP_VERSION));
    }

    #[test]
    fn each_outcome_comes_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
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

    #[test]
    fn a_damaged_or_foreign_entry_is_a_miss_with_no_error() {
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        cache.put(&Entry::new(&k, &compiled()).unwrap());
        std::fs::set_permissions(cache.file(&k), std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(cache.get(&k), None);
        std::fs::set_permissions(cache.file(&k), std::fs::Permissions::from_mode(0o644)).unwrap();
        let warning = cache.warning().expect("a read error is a warning");
        assert_eq!(warning.code, "react_compiler_cache");
        assert!(warning.message.contains("cannot read") && warning.message.contains("cache/react-compiler/"), "{}", warning.message);
        assert!(!warning.message.contains(&dir.path().display().to_string()), "an absolute path: {}", warning.message);
        let other = some_key("y");
        std::fs::create_dir_all(cache.file(&other)).unwrap();
        assert_eq!(cache.get(&other), None);
        // Only the first error is the warning.
        assert!(cache.warning().is_some_and(|w| w.message == warning.message));
    }

    /// A write that fails in the middle (a full disk) leaves no entry and no temporary file, and is a warning; a
    /// read-only directory is a warning too. The cache never returns the error.
    #[test]
    fn a_write_that_fails_leaves_no_entry_and_is_a_warning() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        cache.put_with(&entry, |file, bytes| {
            file.write_all(&bytes[..bytes.len() / 2])?;
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        });
        assert_eq!(cache.get(&k), None);
        let parent = cache.file(&k).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0, "a file stayed in {}", parent.display());
        let warning = cache.warning().expect("a failed write is a warning");
        assert_eq!(warning.code, "react_compiler_cache");
        assert!(warning.message.contains("cannot write"), "{}", warning.message);

        let read_only = tempfile::tempdir().unwrap();
        std::fs::set_permissions(read_only.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..50 {
                        writer.put(entry);
                    }
                });
            }
            let read = scope.spawn(|| {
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
    /// gets the file only by the rename after the whole write. The temporary file is no entry.
    #[test]
    fn the_temporary_file_of_a_killed_write_is_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cache = test_cache(dir.path());
        let k = some_key("x");
        let entry = Entry::new(&k, &compiled()).unwrap();
        let parent = cache.file(&k).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&parent).unwrap();
        let text = cache_text(&entry).unwrap();
        // What a write that stops after half of the bytes leaves.
        let partial = tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile_in(&parent).unwrap();
        std::fs::write(partial.path(), &text.as_bytes()[..text.len() / 2]).unwrap();
        let (_, partial) = partial.keep().unwrap();
        assert_eq!(cache.get(&k), None);
        cache.put(&entry);
        assert_eq!(cache.get(&k), Some(entry));
        assert!(partial.is_file());
        assert!(cache.warning().is_none());
    }

    #[test]
    fn a_cache_directory_is_refused_in_the_output_the_maps_or_the_sources() {
        let root = tempfile::tempdir().unwrap();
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
            assert!(!dir.exists(), "the check made {}", dir.display());
            assert_eq!(cache.dir, dir);
        }
    }
}
