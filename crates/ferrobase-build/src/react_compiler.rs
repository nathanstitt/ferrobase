//! React Compiler as a step of the build: the setting of one build, the test of which files the step
//! compiles, the call of the compiler on a thread with its own stack, the tally and the report.
//!
//! **The setting.** The option [`ReactCompiler::Off`] turns the step off. Else the app's `package.json` can
//! turn it off with `"ferrobase": { "reactCompiler": false }`. An app with no `react` package has the step
//! off. An app whose React is older than 19 is an error: the output imports `react/compiler-runtime`, which
//! React 19 has.
//!
//! **The files.** App source and package source: a `.ts`, `.tsx`, `.js` or `.jsx` file that is app code
//! (`web::is_app_code`), or that is below the canonical directory of a package of the app (`<app>/packages/*`,
//! also through a link) with no `node_modules` below that directory. A file whose text holds `@flow` is not
//! compiled. No file of `node_modules` is compiled. The compiler reads a file as the bundler does: a `.js` file
//! with JSX in the native build, without JSX in the web build (where JSX in a `.js` file is Rolldown's syntax
//! error).
//!
//! **The order.** The plugin calls [`Step::run`] first on the module's text, before Rolldown removes
//! TypeScript and JSX: the compiler finds a component by its JSX and its hooks. Its output keeps TypeScript
//! and JSX (it drops only the type annotations inside a compiled function), so Rolldown still reads the
//! module by its extension. When the build makes source maps, the step gives Rolldown the map of its output,
//! and Rolldown joins it to the maps of the later steps.
//!
//! **The stack.** A stack overflow is no panic: it ends the process, and the compiler's guard cannot catch it.
//! Nested JSX overflows a 2 MiB thread at 255 levels in a debug build (1,014 in a release build). The
//! threads that run the plugin hooks are not the build's (Rolldown's tasks run on the caller's runtime), so
//! each compile runs on its own thread with a stack of [`COMPILE_STACK`] bytes, and the hook waits for it.
//! The memory of a stack is reserved, and only the pages that the compiler uses are touched.
//!
//! **The report.** Each file that the step reads is compiled, unchanged, already compiled (it imports the
//! memo cache function: the compiler reads none of its functions) or failed. A function that the compiler did
//! not compile is in the report with its place and reasons, also one that the port skips with no diagnostic
//! (the reason `NO_REASON`); it is no warning (the Babel plugin is silent too). A function that needs no memo
//! slot is compiled with no cache call. A file on which the compiler fails as a whole (its parser rejects the file, a
//! fatal result, or a caught panic) is built as it is, and gives one warning `react_compiler_failed`.
//! The tally is sorted at the end, so the report does not depend on the order in which Rolldown calls
//! the hook.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use ferrobase_react_compiler::{COMPILER_CRATE, COMPILER_VERSION, Input, Options, Outcome, Outlining, Skipped, compile, options_text};

use crate::diagnostic::Diagnostic;
use crate::error::BuildError;
use crate::output::ReactCompiler;
use crate::sources::{display, node_package_root};
use crate::web::{is_app_code, split_query};

/// The stack size of the thread of one compile: 64 MiB, room for about 8,000 levels of nested JSX in a debug
/// build and more than 30,000 in a release build.
pub(crate) const COMPILE_STACK: usize = 64 * 1024 * 1024;

/// The first React version with `react/compiler-runtime`.
const FIRST_REACT: u64 = 19;

/// What React Compiler did in one build. The JSON form has camelCase names. A file is named relative to the
/// app with `/` (a file of a package that the app links from outside is named through the link,
/// `packages/<name>/…`); a column counts characters, as in [`Diagnostic`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactCompilerReport {
    /// `on`, `off (option)`, `off (package.json)` or `off (no react)`.
    pub state: String,
    /// `oxc_react_compiler 0.158.0` when the state is `on`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiler: Option<String>,
    /// The files that the compiler changed.
    pub compiled_files: u64,
    /// The files that the compiler read and did not change.
    pub unchanged_files: u64,
    /// The files that already import the memo cache function of `react/compiler-runtime` (compiled before):
    /// the compiler reads none of their functions, and none is counted or skipped.
    pub already_compiled_files: u64,
    /// The files on which the compiler failed as a whole; each one is built as it is and is a warning.
    pub failed_files: u64,
    /// The functions that the compiler did not compile: the length of `skipped`.
    pub skipped_functions: u64,
    /// The functions that a `"use no memo"` directive (of the function or of its file) kept from the compiler.
    pub opted_out_functions: u64,
    /// Each function that was not compiled, sorted by file, line, column and reason.
    pub skipped: Vec<SkippedFunction>,
    /// Each function with notes of the compiler that do not stop it (as "useMemo() result is unused"),
    /// sorted as `skipped`. The function was compiled or skipped all the same.
    pub notes: Vec<SkippedFunction>,
    /// Each file on which the compiler failed, sorted by file.
    pub failed: Vec<FailedFile>,
    /// The files that came from the cache (none: the build has no cache yet).
    pub cache_hits: u64,
    /// The files that the cache did not have (none: the build has no cache yet).
    pub cache_misses: u64,
}

/// A function that the compiler did not compile (or, in [`ReactCompilerReport::notes`], a function with
/// notes). The field order gives the sort order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct SkippedFunction {
    /// The file, relative to the app.
    pub file: String,
    /// The line of the function, from 1; 0 when the compiler gives no place.
    pub line: u32,
    /// The column of the function, from 1, in characters; 0 when the compiler gives no place.
    pub column: u32,
    /// The reason of the first diagnostic.
    pub reason: String,
    /// The compiler's name of the function; none for diagnostics outside each function.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Each diagnostic of the function, in source order: at least one.
    pub diagnostics: Vec<FunctionDiagnostic>,
}

/// One diagnostic of the compiler for a function.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct FunctionDiagnostic {
    /// The line, from 1; 0 when the compiler gives no place.
    pub line: u32,
    /// The column, from 1, in characters; 0 when the compiler gives no place.
    pub column: u32,
    /// The compiler's message.
    pub reason: String,
}

/// A file on which the compiler failed as a whole.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct FailedFile {
    /// The file, relative to the app.
    pub file: String,
    /// Why the compiler failed.
    pub reason: String,
}

impl ReactCompilerReport {
    /// The field of the web build id or of the native bundle id, for the build `build`.
    pub(crate) fn id_text(&self, build: Build) -> String {
        if self.state == "on" {
            format!("react compiler {COMPILER_CRATE} {COMPILER_VERSION} {}", options_text(build.options()))
        } else {
            "no react compiler".into()
        }
    }
}

/// The report of a build with the step off; `state` is the reason.
pub(crate) fn off_report(state: &str) -> ReactCompilerReport {
    ReactCompilerReport { state: state.to_string(), ..ReactCompilerReport::default() }
}

/// The setting of one build, read one time before the bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Setting {
    /// The step runs.
    On,
    /// The step does not run; the text is the report's state.
    Off(&'static str),
}

/// The setting of the build of `app` (a canonical directory). See the module documentation.
///
/// # Errors
///
/// [`BuildError::ReactCompilerConfig`] when the app's `package.json` is not JSON, its `ferrobase` is not an
/// object, or `ferrobase.reactCompiler` is not `true` or `false`, or when the app's `react` has no valid
/// `version`; [`BuildError::ReactCompilerReact`] when the app's React is older than 19; [`BuildError::Io`]
/// when a file cannot be read.
pub(crate) fn setting(app: &Path, option: ReactCompiler) -> Result<Setting, BuildError> {
    if option == ReactCompiler::Off {
        return Ok(Setting::Off("off (option)"));
    }
    let config = |reason: &str| BuildError::ReactCompilerConfig { reason: format!("package.json: {reason}") };
    let path = app.join("package.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let package: serde_json::Value = serde_json::from_str(&text).map_err(|error| config(&format!("not valid JSON: {error}")))?;
            if let Some(ferrobase) = package.get("ferrobase") {
                let ferrobase = ferrobase.as_object().ok_or_else(|| config("ferrobase must be an object"))?;
                match ferrobase.get("reactCompiler") {
                    None | Some(serde_json::Value::Bool(true)) => {}
                    Some(serde_json::Value::Bool(false)) => return Ok(Setting::Off("off (package.json)")),
                    Some(_) => return Err(config("ferrobase.reactCompiler must be true or false")),
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(BuildError::Io { action: "read", path, source }),
    }
    let version = package_version(app, "react").map_err(|error| match error {
        VersionError::Read { path, source } => BuildError::Io { action: "read", path, source },
        VersionError::Invalid { path, reason } => BuildError::ReactCompilerConfig { reason: format!("{}: {reason}", display(app, &path)) },
    })?;
    let Some(version) = version else { return Ok(Setting::Off("off (no react)")) };
    if major(&version).is_some_and(|major| major >= FIRST_REACT) {
        Ok(Setting::On)
    } else {
        Err(BuildError::ReactCompilerReact { version })
    }
}

/// The first number of a version (`19` of `19.3.0`), or `None` when the version does not start with a number.
fn major(version: &str) -> Option<u64> {
    let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Why the `version` of a package cannot be read.
#[derive(Debug)]
pub(crate) enum VersionError {
    /// The package file cannot be read.
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The package file is not JSON or has no `version` text.
    Invalid {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        reason: String,
    },
}

/// The `version` of the package `name` of the app, found as the bundler finds it (the app's `node_modules`,
/// else the `node_modules` of a directory above the app); `None` when the package is not installed.
///
/// # Errors
///
/// A [`VersionError`] when the package file cannot be read, is not JSON, or has no `version` text.
pub(crate) fn package_version(app: &Path, name: &str) -> Result<Option<String>, VersionError> {
    let root = node_package_root(app, name).map_err(|(path, source)| VersionError::Read { path, source })?;
    let Some(root) = root else { return Ok(None) };
    let path = root.join("package.json");
    let text = std::fs::read_to_string(&path).map_err(|source| VersionError::Read { path: path.clone(), source })?;
    let invalid = |reason: String| VersionError::Invalid { path: path.clone(), reason };
    let package: serde_json::Value = serde_json::from_str(&text).map_err(|e| invalid(format!("is not JSON: {e}")))?;
    match package.get("version").and_then(serde_json::Value::as_str) {
        Some(version) => Ok(Some(version.to_string())),
        None => Err(invalid(format!("has no version; reinstall {name}"))),
    }
}

/// The compiled text of one module.
#[derive(Debug)]
pub(crate) struct Module {
    /// The compiler's output: TypeScript and JSX stay.
    pub(crate) code: String,
    /// The map from `code` to the module's text, when the build makes source maps. Its one source is the module
    /// id, with the module's text as its content, as in the maps of Rolldown's own transforms.
    pub(crate) map: Option<oxc_sourcemap::SourceMap<'static>>,
}

/// The compiler's map (JSON) of `compiled` as Rolldown reads it: its one source is the module `id` (the
/// compiler names it as the app shows it), with `source` as its content.
///
/// Places inside a compiled function: the compiler (vendored from Oxc 0.158.0) gives each statement, call, JSX
/// element and name that it took from the source the place of that source, also in an outlined `_temp`
/// function (the place where the app wrote it). The code that it writes itself (the memo cache call
/// `const $ = _c(n)`, the test of a slot `if ($[0] !== x)`, the stores `$[0] = x`, `} else {`) has no source.
/// The compiler gives it no token, so the step gives it one with no source: at the first character of each line
/// whose code starts before the line's first token (a line with no token, or `if ($[0] !== x)`, whose first
/// token is the dependency `x`). Without it, a lookup at that code gives the token before it or the next token
/// on its line, which is the place of other code: `const $ = _c(n)` mapped to the function's `{`, and
/// `if ($[0] !== x)` to `x`. A name that the scaffolding reads (the `x` of `$[0] !== x`) keeps the place that
/// the compiler gives it: the place of the source code that uses it.
fn module_map(json: &str, id: &str, source: &str, compiled: &str) -> Result<oxc_sourcemap::SourceMap<'static>, String> {
    let map = oxc_sourcemap::SourceMap::from_json_string(json).map_err(|e| format!("the compiler's source map cannot be read: {e}"))?;
    let mut tokens: Vec<oxc_sourcemap::Token> = map.get_tokens().collect();
    tokens.sort_by_key(|t| (t.get_dst_line(), t.get_dst_col()));
    let mut builder = oxc_sourcemap::SourceMapBuilder::default();
    let source_id = builder.set_source_and_content(id, source);
    let mut next = tokens.iter().peekable();
    for (line, text) in (0..).zip(compiled.split('\n')) {
        // The column of the line's first character that is not white space (the compiler indents with tabs).
        let code_start = u32::try_from(text.len() - text.trim_start().len()).unwrap_or(u32::MAX);
        let first = next.peek().filter(|t| t.get_dst_line() == line).map(|t| t.get_dst_col());
        if !text.trim().is_empty() && first.is_none_or(|column| column > code_start) {
            builder.add_token(line, code_start, 0, 0, None, None);
        }
        while let Some(token) = next.next_if(|t| t.get_dst_line() == line) {
            let name = token.get_name_id().and_then(|n| map.get_name(n)).map(|n| builder.add_name(n));
            let src = token.get_source_id().map(|_| source_id);
            builder.add_token(line, token.get_dst_col(), token.get_src_line(), token.get_src_col(), src, name);
        }
    }
    Ok(builder.into_sourcemap().into_owned())
}

/// What the step found, file by file, in the order in which Rolldown called the hook.
#[derive(Debug, Default)]
struct Tally {
    compiled: u64,
    unchanged: u64,
    already_compiled: u64,
    opted_out: u64,
    skipped: Vec<SkippedFunction>,
    notes: Vec<SkippedFunction>,
    failed: Vec<FailedFile>,
}

impl Tally {
    fn add(&mut self, file: &str, source: &str, skipped: Vec<Skipped>, notes: Vec<Skipped>, opted_out: usize) {
        self.skipped.extend(skipped.into_iter().map(|s| function(file, source, s)));
        self.notes.extend(notes.into_iter().map(|s| function(file, source, s)));
        self.opted_out += u64::try_from(opted_out).unwrap_or(u64::MAX);
    }
}

/// The step of one bundle run. A plugin holds it when the setting is on.
#[derive(Debug)]
pub(crate) struct Step {
    /// The app directory, canonical.
    app: PathBuf,
    /// The canonical directory of each package of the app, with its name as the app shows it
    /// (`packages/<name>`).
    packages: BTreeMap<PathBuf, String>,
    /// Make a source map of each compiled module.
    map: bool,
    /// The build that the step is for.
    build: Build,
    tally: Mutex<Tally>,
}

/// The build that a step is for: it gives the options of the compiler that differ between the builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Build {
    /// The web build.
    Web,
    /// The native build.
    Native,
}

impl Build {
    /// The compiler's options in this build. The step compiles with them, and the id text names them all
    /// ([`options_text`]), so a build id changes when an option changes.
    ///
    /// - `jsx_in_js`: the compiler must read a file as the bundler does. The native build reads `.js`, `.mjs` and
    ///   `.cjs` with JSX; the web build does not, so a JSX element there is Rolldown's syntax error, at the place in
    ///   the source (from the compiler's output, the place would be in the output).
    /// - `outlining`: off in the native build, where the worklets transform must find each worklet in the place
    ///   where the app wrote it (see [`Outlining`]).
    pub(crate) fn options(self) -> Options {
        match self {
            Build::Web => Options { jsx_in_js: false, outlining: Outlining::On },
            Build::Native => Options { jsx_in_js: true, outlining: Outlining::Off },
        }
    }
}

impl Step {
    /// The step for the app `app` (a canonical directory) in the build `build`; `map` when the build makes source
    /// maps.
    ///
    /// # Errors
    ///
    /// A [`BuildError::Io`] when `<app>/packages` cannot be read.
    pub(crate) fn new(app: &Path, map: bool, build: Build) -> Result<Self, BuildError> {
        let mut packages = BTreeMap::new();
        for (name, dir) in crate::server_bundle::package_dirs(app)? {
            if let Ok(root) = dir.canonicalize() {
                packages.entry(root).or_insert_with(|| format!("packages/{name}"));
            }
        }
        Ok(Self { app: app.to_path_buf(), packages, map, build, tally: Mutex::new(Tally::default()) })
    }

    /// The package root that holds `file` with no `node_modules` below it.
    fn package_of(&self, file: &Path) -> Option<(&PathBuf, &String)> {
        self.packages
            .iter()
            .find(|(root, _)| file.strip_prefix(root).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules")))
    }

    /// Whether the module `id` is app or package source that the compiler reads (see the module documentation).
    pub(crate) fn wants(&self, id: &str, code: &str) -> bool {
        if id.contains('\0') {
            return false;
        }
        let path = split_query(id).0;
        let script = Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|ext| matches!(ext, "ts" | "tsx" | "js" | "jsx"));
        script && !code.contains("@flow") && (is_app_code(&self.app, path) || self.package_of(Path::new(path)).is_some())
    }

    /// The name of `file` in the report and for the compiler: as errors name it; a file of a package that the
    /// app links from outside is named through the link.
    fn name(&self, file: &Path) -> String {
        if !file.starts_with(&self.app)
            && let Some((root, name)) = self.package_of(file)
            && let Ok(rest) = file.strip_prefix(root)
        {
            return format!("{name}/{}", rest.to_string_lossy().replace('\\', "/"));
        }
        display(&self.app, file)
    }

    /// Compiles the module `id`. `None`: the step does not read the module, or the compiler changed nothing,
    /// or failed (the caller keeps `code`).
    pub(crate) fn run(&self, id: &str, code: &str) -> Option<Module> {
        if !self.wants(id, code) {
            return None;
        }
        let path = split_query(id).0;
        let file = self.name(Path::new(path));
        let input = Input { name: &file, source: code, map: self.map, options: self.build.options() };
        let outcome = compile_on_own_stack(&input);
        let mut tally = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        match outcome {
            Outcome::Compiled { code: compiled, map, skipped, notes, opted_out } => {
                let map = match map.map(|json| module_map(&json, path, code, &compiled)).transpose() {
                    Ok(map) => map,
                    Err(reason) => {
                        tally.failed.push(FailedFile { file, reason });
                        return None;
                    }
                };
                tally.compiled += 1;
                tally.add(&file, code, skipped, notes, opted_out);
                Some(Module { code: compiled, map })
            }
            Outcome::Unchanged { skipped, notes, opted_out } => {
                tally.unchanged += 1;
                tally.add(&file, code, skipped, notes, opted_out);
                None
            }
            Outcome::AlreadyCompiled => {
                tally.already_compiled += 1;
                None
            }
            Outcome::Failed { reason } => {
                tally.failed.push(FailedFile { file, reason });
                None
            }
        }
    }

    /// The report, and one warning `react_compiler_failed` for each failed file, sorted by file.
    pub(crate) fn finish(&self) -> (ReactCompilerReport, Vec<Diagnostic>) {
        let tally = std::mem::take(&mut *self.tally.lock().unwrap_or_else(PoisonError::into_inner));
        let Tally { compiled, unchanged, already_compiled, opted_out, mut skipped, mut notes, mut failed } = tally;
        skipped.sort();
        notes.sort();
        failed.sort();
        let warnings = failed
            .iter()
            .map(|f| {
                Diagnostic::new(
                    "react_compiler_failed",
                    format!("React Compiler cannot compile the file, so it is built as it is: {}", f.reason),
                )
                .in_file(f.file.clone())
            })
            .collect();
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let report = ReactCompilerReport {
            state: "on".into(),
            compiler: Some(format!("{COMPILER_CRATE} {COMPILER_VERSION}")),
            compiled_files: compiled,
            unchanged_files: unchanged,
            already_compiled_files: already_compiled,
            failed_files: count(failed.len()),
            skipped_functions: count(skipped.len()),
            opted_out_functions: opted_out,
            skipped,
            notes,
            failed,
            cache_hits: 0,
            cache_misses: 0,
        };
        (report, warnings)
    }
}

/// Runs the compiler on a thread with a stack of [`COMPILE_STACK`] bytes, and waits for it.
fn compile_on_own_stack(input: &Input<'_>) -> Outcome {
    std::thread::scope(|scope| {
        let worker =
            std::thread::Builder::new().name("react-compiler".into()).stack_size(COMPILE_STACK).spawn_scoped(scope, || compile(input));
        match worker {
            // The compiler's guard catches a panic, so the thread ends with an outcome.
            Ok(handle) => handle.join().unwrap_or_else(|_| Outcome::Failed { reason: "the compiler thread stopped".into() }),
            Err(error) => Outcome::Failed { reason: format!("cannot start the compiler's thread: {error}") },
        }
    })
}

/// A function of the compiler's result as the report holds it.
fn function(file: &str, source: &str, skipped: Skipped) -> SkippedFunction {
    let diagnostics: Vec<FunctionDiagnostic> = skipped
        .diagnostics
        .into_iter()
        .map(|d| FunctionDiagnostic { line: d.line, column: char_column(source, d.line, d.column), reason: d.reason })
        .collect();
    SkippedFunction {
        file: file.to_string(),
        line: skipped.line,
        column: char_column(source, skipped.line, skipped.column),
        reason: diagnostics.first().map(|d| d.reason.clone()).unwrap_or_default(),
        name: skipped.name,
        diagnostics,
    }
}

/// The text of line `line` (from 1) of `source`, without its end; a line ends at LF, CRLF or CR, and a BOM at
/// the start is not part of the first line.
fn line_text(source: &str, line: u32) -> Option<&str> {
    let mut rest = source.strip_prefix('\u{feff}').unwrap_or(source);
    for _ in 1..line {
        let end = rest.find(['\n', '\r'])?;
        let after = if rest[end..].starts_with("\r\n") { end + 2 } else { end + 1 };
        rest = &rest[after..];
    }
    Some(rest.find(['\n', '\r']).map_or(rest, |end| &rest[..end]))
}

/// The column in characters of the compiler's column `column` (from 1, in UTF-16 code units) on line `line`.
/// A place of 0 stays 0.
fn char_column(source: &str, line: u32, column: u32) -> u32 {
    if line == 0 || column == 0 {
        return column;
    }
    let Some(text) = line_text(source, line) else { return column };
    let (mut units, mut chars) = (0_u32, 0_u32);
    for c in text.chars() {
        if units >= column - 1 {
            break;
        }
        units += u32::try_from(c.len_utf16()).unwrap_or(2);
        chars += 1;
    }
    chars + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn the_major_version_is_the_first_number() {
        assert_eq!(major("19.3.0"), Some(19));
        assert_eq!(major("18.3.1"), Some(18));
        assert_eq!(major("19.0.0-rc.1"), Some(19));
        assert_eq!(major("^19"), None);
        assert_eq!(major(""), None);
    }

    #[test]
    fn a_column_counts_characters() {
        // "😀" is two UTF-16 units and one character: the compiler's column 5 after "a😀b" is the character column 4.
        let source = "\u{feff}a😀bc\r\nx😀y\rz";
        assert_eq!(char_column(source, 1, 5), 4);
        assert_eq!(char_column(source, 2, 4), 3);
        assert_eq!(char_column(source, 3, 1), 1);
        assert_eq!(char_column(source, 0, 0), 0);
        assert_eq!(line_text(source, 2), Some("x😀y"));
        assert_eq!(line_text(source, 4), None);
    }

    #[test]
    fn the_setting_reads_the_option_the_key_and_the_react_version() {
        let dir = app();
        let root = dir.path().canonicalize().unwrap();
        let write = |name: &str, text: &str| {
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        assert_eq!(setting(&root, ReactCompiler::Off).unwrap(), Setting::Off("off (option)"));
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap(), Setting::Off("off (no react)"));
        write("node_modules/react/package.json", r#"{"version": "19.3.0"}"#);
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap(), Setting::On);
        write("package.json", r#"{"ferrobase": {"reactCompiler": true}}"#);
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap(), Setting::On);
        write("package.json", r#"{"ferrobase": {}}"#);
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap(), Setting::On);
        write("package.json", r#"{"ferrobase": {"reactCompiler": false}}"#);
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap(), Setting::Off("off (package.json)"));
        write("package.json", "{}");
        write("node_modules/react/package.json", r#"{"name": "react"}"#);
        let error = setting(&root, ReactCompiler::FromApp).unwrap_err();
        assert_eq!(error.to_string(), "node_modules/react/package.json: has no version; reinstall react");
        write("node_modules/react/package.json", r#"{"version": "experimental"}"#);
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap_err().code(), "react_compiler_react_version");
    }

    #[test]
    fn a_failed_file_is_in_the_report_and_is_one_warning() {
        let dir = app();
        let root = dir.path().canonicalize().unwrap();
        let step = Step::new(&root, true, Build::Web).unwrap();
        let broken = root.join("app/b.tsx").display().to_string();
        let other = root.join("app/a.tsx").display().to_string();
        assert!(step.run(&broken, "export const = 1\n").is_none());
        let module = step.run(&other, "export function A() {\n    return <p>a</p>\n}\n").unwrap();
        let map = module.map.unwrap();
        assert_eq!(map.get_sources().collect::<Vec<_>>(), [other.as_str()]);
        assert!(step.run(&root.join("app/c.ts").display().to_string(), "export const c = 1\n").is_none());
        let (report, warnings) = step.finish();
        assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (1, 1, 1));
        assert_eq!(report.failed[0].file, "app/b.tsx");
        assert!(report.failed[0].reason.starts_with("cannot parse"), "{:?}", report.failed);
        assert_eq!(warnings.len(), 1);
        assert_eq!((warnings[0].code.as_str(), warnings[0].file.as_deref()), ("react_compiler_failed", Some("app/b.tsx")));
    }

    /// The input of `the_compiler_reads_the_source_before_the_typescript_and_jsx_transform` (tests/react_compiler.rs)
    /// fails that test in the wrong order: after the JSX transform, a component that calls no hook is no longer
    /// found, and the compiler changes nothing.
    #[test]
    fn after_the_jsx_transform_a_component_without_hooks_is_not_compiled() {
        let source = "export default function Home(props: { label?: string }) {\n    const text = `${props.label} x`\n    return <Text>{text}</Text>\n}\n";
        let transformed = "import { jsx as _jsx } from 'react/jsx-runtime'\nexport default function Home(props) {\n    const text = `${props.label} x`\n    return _jsx(Text, { children: text })\n}\n";
        let run = |name, source| compile(&Input { name, source, map: false, options: Build::Native.options() });
        assert!(matches!(run("app/index.tsx", source), Outcome::Compiled { .. }));
        assert!(matches!(run("app/index.js", transformed), Outcome::Unchanged { .. }));
    }

    #[test]
    fn a_file_of_a_linked_package_is_named_through_the_link() {
        let dir = app();
        let root = dir.path().canonicalize().unwrap();
        let (app, outside) = (root.join("app"), root.join("outside/widgets"));
        std::fs::create_dir_all(app.join("packages")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, app.join("packages/widgets")).unwrap();
        let step = Step::new(&app, false, Build::Web).unwrap();
        let id = outside.join("ui/button.tsx").display().to_string();
        let file = "export function Button() {\n    const ref = useRef(0)\n    ref.current = 1\n    return <p>{ref.current}</p>\n}\n";
        assert!(step.run(&id, file).is_none());
        let (report, _) = step.finish();
        assert_eq!(report.unchanged_files, 1, "{report:?}");
        assert_eq!(report.skipped.len(), 1, "{report:?}");
        assert_eq!(report.skipped[0].file, "packages/widgets/ui/button.tsx");
        assert_eq!(step.name(&app.join("app/x.tsx")), "app/x.tsx");
    }

    #[test]
    fn the_step_reads_app_and_package_source_only() {
        let dir = app();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("packages/notes")).unwrap();
        let step = Step::new(&root, false, Build::Web).unwrap();
        let id = |path: &str| root.join(path).display().to_string();
        assert!(step.wants(&id("app/index.tsx"), ""));
        assert!(step.wants(&id("lib/x.js"), ""));
        assert!(step.wants(&id("packages/notes/x.jsx"), ""));
        assert!(step.wants(&format!("{}?raw", id("app/index.ts")), ""));
        assert!(!step.wants(&id("app/index.tsx"), "// @flow\n"));
        assert!(!step.wants(&id("app/data.json"), ""));
        assert!(!step.wants(&id("app/x.mjs"), ""));
        assert!(!step.wants(&id("node_modules/pkg/index.js"), ""));
        assert!(!step.wants(&id("packages/notes/node_modules/pkg/index.js"), ""));
        assert!(!step.wants("\0virtual:one-entry", ""));
        assert!(!step.wants("/elsewhere/index.tsx", ""));
    }
}
