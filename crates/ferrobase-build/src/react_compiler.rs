//! React Compiler as a step of the build: the setting of one build, the test of which files the step
//! compiles, the call of the compiler on a thread with its own stack, the tally and the report.
//!
//! **The setting.** The option [`ReactCompiler::Off`] turns the step off. Else the app's `package.json` can
//! turn it off with `"ferrobase": { "reactCompiler": false }`. An app with no `react` package has the step
//! off. The output imports the function `c` of `react/compiler-runtime`, so the app's React must have that
//! module with that export, and must be React 19 or later (or a prerelease build `0.0.0-…`); else the build
//! stops with an error that names the version and what is missing.
//!
//! **The files.** App source and package source: a `.ts`, `.tsx`, `.js` or `.jsx` file that is app code
//! (`web::is_app_code`), or that is below the canonical directory of a package of the app (`<app>/packages/*`,
//! also through a link) with no `node_modules` below that directory. A Flow file is not compiled and the
//! report counts it: a file with a `@flow` or `@noflow` pragma in the comments before its first code
//! ([`has_flow_pragma`]). No file of `node_modules` is compiled. The compiler reads a file as the bundler does:
//! a `.js` file with JSX, in both builds (`crate::syntax`).
//!
//! **One React.** A compiled file imports `react/compiler-runtime`, which the bundler resolves from the file's
//! directory. When the `react` package that the file's directory finds is not the app's (a linked package with
//! its own `node_modules/react`), the build stops with an error that names the file and the two copies: the
//! runtime would come from another copy of React than the app's, or from none.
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
//! **Slow compiles.** The time of one compile grows with the size of a component and the depth of its nested closures
//! (the crate's "Known limits of the port"), and a thread cannot be stopped from outside. While a compile runs, the
//! build's [`CompileWatch`] has its file: a compile that runs longer than the watch's threshold ([`SLOW_COMPILE`])
//! gives one log line at `warn` for the file, and a caller that stops the build (a time limit) can name the files
//! that were still compiling. A file with a file-level `"use no memo"` is not given to the compiler (the crate's
//! "Known limits of the port").
//!
//! **The report.** Each file that the step reads is compiled, unchanged, already compiled (it imports the
//! memo cache function: the compiler reads none of its functions) or failed. A function that the compiler did
//! not compile is in the report with its place and reasons, also one that the port skips with no diagnostic
//! (the reason `NO_REASON`); it is no warning (the Babel plugin is silent too). A function that needs no memo
//! slot is compiled with no cache call. A file on which the compiler fails as a whole (its parser rejects the file, a
//! fatal result, or a caught panic) is built as it is, and gives one warning `react_compiler_failed`.
//! The tally is sorted at the end, so the report does not depend on the order in which Rolldown calls
//! the hook.
//!
//! **The cache.** With a cache directory (`BuildOptions::cache`, `NativeOptions::cache`), the step reads the
//! compiler's outcome of a file from the cache when it has the entry, and else compiles the file and writes the
//! entry ([`cache`]: the key, what an entry holds, the faults). A hit goes through the same code as a compile
//! (the map, the check of one React, the tally), so the output and the report do not change, but for the counts
//! `cacheHits` and `cacheMisses`. A hit is an entry from before the build: a file that the build compiled in its first
//! bundle run is a miss in the second run too. A Flow file is decided before the cache and is neither.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use cache::{Cache, Entry};
use ferrobase_react_compiler::{
    Bounds, COMPILER_CRATE, COMPILER_VERSION, Input, LIMIT_REASON, Options, Outcome, Outlining, Skipped, compile_within, options_text,
};
use oxc::{
    allocator::Allocator,
    ast::ast::{Argument, AssignmentExpression, CallExpression},
    ast_visit::{Visit, walk},
    parser::Parser,
    span::SourceType,
    syntax::module_record::{ExportExportName, ExportImportName},
};
pub use watch::{CompileWatch, SLOW_COMPILE};

pub(crate) mod cache;
pub(crate) mod watch;

use crate::client_packages::ClientPackage;
use crate::diagnostic::Diagnostic;
use crate::error::BuildError;
use crate::output::ReactCompiler;
use crate::sources::{display, node_package_root, path_from};
use crate::syntax;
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
    /// The app and package files that the compiler does not read because they are Flow files: a `@flow` or
    /// `@noflow` pragma in the comments before their first code.
    pub flow_files: u64,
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
    /// The files whose result came from an entry of the cache that was there before the build (0 with no cache).
    pub cache_hits: u64,
    /// The files that the build compiled with a cache: the cache had no good entry for them, or the build wrote
    /// the entry itself in an earlier bundle run (0 with no cache). A Flow file is neither.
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
    /// The field of the web build id or of the native bundle id, for the build `build`: the compiler, its options,
    /// and `worklet-directives=on` when the build writes the directives before the compiler
    /// ([`Build::worklet_directives`]: the web build and the native build both write them).
    pub(crate) fn id_text(&self, build: Build) -> String {
        if self.state == "on" {
            let directives = if build.worklet_directives() { " worklet-directives=on" } else { "" };
            format!("react compiler {COMPILER_CRATE} {COMPILER_VERSION} {}{directives}", options_text(build.options()))
        } else {
            "no react compiler".into()
        }
    }
}

impl Build {
    /// The options text of a cache key: the compiler's options ([`options_text`]) and whether the directive
    /// pass runs (`worklet-directives=on|off`), for each build. The native dev build adds `build=native-dev`: its
    /// entries are its own (plan of part 5e, Task 8), while the web dev build shares the entries of the web build.
    pub(crate) fn key_text(self) -> String {
        let directives = if self.worklet_directives() { "on" } else { "off" };
        let build = if self == Build::NativeDev { " build=native-dev" } else { "" };
        format!("{} worklet-directives={directives}{build}", options_text(self.options()))
    }
}

/// The report of a build with the step off; `state` is the reason.
pub(crate) fn off_report(state: &str) -> ReactCompilerReport {
    ReactCompilerReport { state: state.to_string(), ..ReactCompilerReport::default() }
}

/// The package roots of the app (`<app>/packages/<name>`, canonical), each with its name `packages/<name>`, and the
/// canonical directory of each client package of `client` (a Rust package's companion under `node_modules` included,
/// ruling 7): the source that the compiler reads beside the app's own.
///
/// # Errors
///
/// A [`BuildError::Io`] when `<app>/packages` cannot be read.
pub(crate) fn source_packages(app: &Path, client: &[ClientPackage]) -> Result<BTreeMap<PathBuf, String>, BuildError> {
    let mut packages = BTreeMap::new();
    for (name, dir) in crate::schema_bundle::package_dirs(app)? {
        if let Ok(root) = dir.canonicalize() {
            packages.entry(root).or_insert_with(|| format!("packages/{name}"));
        }
    }
    add_client_sources(app, &mut packages, client);
    Ok(packages)
}

/// Adds each package of `client` to `packages`, named by its directory relative to the app through its link path
/// (`node_modules/<npm>` for a companion): its canonical directory, and `<app>/<that name>`, the form of the module id
/// of a route file that the route table names through the link. A directory that does not exist adds nothing.
fn add_client_sources(app: &Path, packages: &mut BTreeMap<PathBuf, String>, client: &[ClientPackage]) {
    for package in client {
        if let Ok(root) = package.dir.canonicalize() {
            let label = crate::client_packages::dir_label(app, &package.dir);
            // Lexically normalized: a hoisted label (`../node_modules/<npm>`) gives the form that a module id has.
            // The link form as the route table writes it (`<app>/../node_modules/<npm>` for a hoisted companion), and the
            // same path lexically normalized: a module id can come in either form.
            packages.entry(app.join(&label)).or_insert_with(|| label.clone());
            packages.entry(crate::sources::normalize(&app.join(&label))).or_insert_with(|| label.clone());
            packages.entry(root).or_insert(label);
        }
    }
}

/// Whether the module `id` is a script of app or package source of the app `app` with the packages `packages` (see
/// [`source_packages`]): the modules that the compiler reads, and that dev mode gives its footer (spec 9).
pub(crate) fn is_source(app: &Path, packages: &BTreeMap<PathBuf, String>, id: &str) -> bool {
    if id.contains('\0') {
        return false;
    }
    let path = split_query(id).0;
    let script = Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|ext| syntax::COMPILED_EXTENSIONS.contains(&ext));
    let in_package = || {
        packages
            .keys()
            .any(|root| Path::new(path).strip_prefix(root).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules")))
    };
    script && (is_app_code(app, path) || in_package())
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
/// `version`; [`BuildError::ReactCompilerReact`] when the app's React is older than 19, or has no
/// `react/compiler-runtime` with the export `c` ([`react_problem`]); [`BuildError::Io`] when a file cannot be
/// read.
pub(crate) fn setting(app: &Path, option: ReactCompiler) -> Result<Setting, BuildError> {
    if option == ReactCompiler::Off {
        return Ok(Setting::Off("off (option)"));
    }
    let config = |reason: &str| BuildError::ReactCompilerConfig { reason: format!("package.json: {reason}") };
    let path = app.join("package.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let package: serde_json::Value =
                ferrobase_json::from_str(&text).map_err(|error| config(&format!("not valid JSON: {error}")))?;
            match ferrobase_config::app_key(&package, ferrobase_config::AppKey::ReactCompiler)
                .map_err(|_| config("ferrobase must be an object"))?
            {
                None | Some(serde_json::Value::Bool(true)) => {}
                Some(serde_json::Value::Bool(false)) => return Ok(Setting::Off("off (package.json)")),
                Some(_) => return Err(config("ferrobase.reactCompiler must be true or false")),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(BuildError::Io { action: "read", path, source }),
    }
    let version_error = |error| match error {
        VersionError::Read { path, source } => BuildError::Io { action: "read", path, source },
        VersionError::Invalid { path, reason } => BuildError::ReactCompilerConfig { reason: format!("{}: {reason}", display(app, &path)) },
    };
    let root = node_package_root(app, "react").map_err(|(path, source)| BuildError::Io { action: "read", path, source })?;
    let Some(root) = root else { return Ok(Setting::Off("off (no react)")) };
    let version = root_version(&root, "react").map_err(version_error)?;
    match react_problem(&root, &version)? {
        None => Ok(Setting::On),
        Some(problem) => Err(BuildError::ReactCompilerReact { version, problem }),
    }
}

/// Why the React at `root`, of the version `version`, cannot run the compiler's output; `None` when it can.
/// The output calls the function `c` of `react/compiler-runtime`. The test is that module itself (the
/// prerelease builds of React 19 before the runtime have no such module), and the version: React 19 or later,
/// or a prerelease build `0.0.0-…` (`0.0.0-experimental-…`), whose version names no release.
///
/// # Errors
///
/// A [`BuildError::Io`] when a file of the package cannot be read.
fn react_problem(root: &Path, version: &str) -> Result<Option<String>, BuildError> {
    match major(version) {
        Some(0) if version.starts_with("0.0.0-") => {}
        Some(major) if major >= FIRST_REACT => {}
        Some(_) => return Ok(Some("is older than 19".into())),
        None => return Ok(Some("is not a version of React 19 or later".into())),
    }
    let Some(entry) = compiler_runtime(root)? else {
        return Ok(Some("has no module react/compiler-runtime (an early prerelease of React 19)".into()));
    };
    runtime_problem(root, &entry)
}

/// Why the module `entry` of `react/compiler-runtime` (in the React package at `root`) does not give the export `c`;
/// `None` when it does. The module gives `c` when it defines `c` itself. Else it must name other modules: React's
/// module chooses a build of the runtime with `require('./cjs/…')`, and an ES module can re-export
/// (`export * from './…'`, `export { … } from './…'`). Each module that it names must then define the name that it
/// takes from it: each build that it can choose must work. Only one level is followed. The check reads the
/// syntax of each module ([`runtime_module`]), so a comment or a string is no export.
///
/// # Errors
///
/// A [`BuildError::Io`] when a module cannot be read.
fn runtime_problem(root: &Path, entry: &Path) -> Result<Option<String>, BuildError> {
    let read =
        |path: &Path| std::fs::read_to_string(path).map_err(|source| BuildError::Io { action: "read", path: path.to_path_buf(), source });
    let no_c = |file: &Path| format!("has a module react/compiler-runtime with no export `c` ({})", path_from(root, file));
    let unparsed = |file: &Path, reason: String| {
        format!("has a module react/compiler-runtime ({}) that cannot be parsed: {reason}", path_from(root, file))
    };
    let module = match runtime_module(&read(entry)?) {
        Ok(module) => module,
        Err(reason) => return Ok(Some(unparsed(entry, reason))),
    };
    if module.exports.contains("c") {
        return Ok(None);
    }
    if module.follows.is_empty() {
        return Ok(Some(no_c(entry)));
    }
    let dir = entry.parent().unwrap_or(root);
    for Follow { target, name } in &module.follows {
        let Some(file) =
            [dir.join(target), dir.join(format!("{target}.js")), dir.join(target).join("index.js")].into_iter().find(|f| f.is_file())
        else {
            return Ok(Some(format!(
                "has a module react/compiler-runtime ({}) that names {target}, which is not a file",
                path_from(root, entry)
            )));
        };
        match runtime_module(&read(&file)?) {
            Err(reason) => return Ok(Some(unparsed(&file, reason))),
            Ok(module) if !module.exports.contains(name.as_str()) => return Ok(Some(no_c(&file))),
            Ok(_) => {}
        }
    }
    Ok(None)
}

/// The file of `react/compiler-runtime` in the React package at `root`: the target of `./compiler-runtime` in
/// its `exports` map (the `default` condition, else the first file), or `compiler-runtime.js` when the package
/// has no `exports` map. `None` when the package has no such module.
///
/// # Errors
///
/// A [`BuildError::Io`] when `package.json` cannot be read; a `package.json` that is not JSON is no module.
fn compiler_runtime(root: &Path) -> Result<Option<PathBuf>, BuildError> {
    let path = root.join("package.json");
    let text = std::fs::read_to_string(&path).map_err(|source| BuildError::Io { action: "read", path: path.clone(), source })?;
    let package: serde_json::Value = ferrobase_json::from_str(&text).unwrap_or_default();
    let file = match package.get("exports") {
        Some(exports) => {
            let mut target = exports.get("./compiler-runtime");
            while let Some(serde_json::Value::Object(conditions)) = target {
                target = conditions.get("default").or_else(|| conditions.values().next());
            }
            match target.and_then(serde_json::Value::as_str) {
                Some(file) => root.join(file),
                None => return Ok(None),
            }
        }
        None => root.join("compiler-runtime.js"),
    };
    Ok(file.is_file().then_some(file))
}

/// What [`runtime_module`] reads of a module of `react/compiler-runtime`.
#[derive(Debug, Default)]
struct RuntimeModule {
    /// The names that the module defines as exports: `exports.<name> =` or `module.exports.<name> =` (CommonJS, as
    /// React ships it, also inside a function), and the local exports of an ES module.
    exports: BTreeSet<String>,
    /// The relative modules that the module takes `c` from, in source order: each `require('./…')` (with `.js`
    /// added to a target with no extension) and each `export * from './…'`, and each `export { … } from './…'` that
    /// exports `c`.
    follows: Vec<Follow>,
}

/// A relative module that a runtime module takes `c` from, and the name that it takes.
#[derive(Debug, PartialEq, Eq)]
struct Follow {
    target: String,
    name: String,
}

/// Reads the syntax of the module text `text` (as JavaScript, an ES module or a script by its syntax): a comment or
/// a string is not read.
///
/// # Errors
///
/// The parser's first error with its place (`line L, column C: message`, from 1) when the text does not parse.
fn runtime_module(text: &str) -> Result<RuntimeModule, String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::unambiguous()).parse();
    let mut module = RuntimeModule::default();
    if parsed.fatal_error || parsed.diagnostics.has_errors() {
        let Some(error) = parsed.diagnostics.errors().next() else { return Err("the parser stopped".into()) };
        let offset = error.labels.first().map_or(0, oxc::diagnostics::LabeledSpan::offset);
        let before = usize::try_from(offset).ok().and_then(|offset| text.get(..offset)).unwrap_or(text);
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().map_or(0, |last| last.chars().count()) + 1;
        return Err(format!("line {line}, column {column}: {}", error.message));
    }
    let record = &parsed.module_record;
    let relative = |target: &str| (target.starts_with("./") || target.starts_with("../")).then(|| target.to_string());
    for entry in &record.local_export_entries {
        if let ExportExportName::Name(name) = &entry.export_name {
            module.exports.insert(name.name.to_string());
        }
    }
    for entry in record.star_export_entries.iter().filter(|e| e.export_name.is_null()) {
        if let Some(target) = entry.module_request.as_ref().and_then(|r| relative(r.name.as_str())) {
            module.follows.push(Follow { target, name: "c".into() });
        }
    }
    for entry in &record.indirect_export_entries {
        let exports_c = matches!(&entry.export_name, ExportExportName::Name(name) if name.name == "c");
        let target = entry.module_request.as_ref().and_then(|r| relative(r.name.as_str()));
        if let (true, Some(target), ExportImportName::Name(name)) = (exports_c, target, &entry.import_name) {
            module.follows.push(Follow { target, name: name.name.to_string() });
        }
    }
    let mut scan = CommonJsScan::default();
    scan.visit_program(&parsed.program);
    module.exports.extend(scan.exports);
    for target in scan.requires.iter().filter_map(|t| relative(t)) {
        let target = if Path::new(&target).extension().is_some() { target } else { format!("{target}.js") };
        module.follows.push(Follow { target, name: "c".into() });
    }
    Ok(module)
}

/// The CommonJS exports (`exports.<name> =`, `module.exports.<name> =`) and the targets of `require('…')` of a
/// program, in source order.
#[derive(Default)]
struct CommonJsScan {
    exports: Vec<String>,
    requires: Vec<String>,
}

impl<'a> Visit<'a> for CommonJsScan {
    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        if let Some(member) = it.left.as_member_expression()
            && let Some(name) = member.static_property_name()
            && (member.object().is_specific_id("exports") || member.object().is_specific_member_access("module", "exports"))
        {
            self.exports.extend(name.as_str().map(String::from));
        }
        walk::walk_assignment_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if it.callee.is_specific_id("require")
            && let [Argument::StringLiteral(target)] = it.arguments.as_slice()
        {
            self.requires.extend(target.value.as_str().map(String::from));
        }
        walk::walk_call_expression(self, it);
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
    root_version(&root, name).map(Some)
}

/// The `version` of the package `name` whose root is `root`.
///
/// # Errors
///
/// As [`package_version`].
fn root_version(root: &Path, name: &str) -> Result<String, VersionError> {
    let path = root.join("package.json");
    let text = std::fs::read_to_string(&path).map_err(|source| VersionError::Read { path: path.clone(), source })?;
    let invalid = |reason: String| VersionError::Invalid { path: path.clone(), reason };
    let package: serde_json::Value = ferrobase_json::from_str(&text).map_err(|e| invalid(format!("is not JSON: {e}")))?;
    match package.get("version").and_then(serde_json::Value::as_str) {
        Some(version) => Ok(version.to_string()),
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
/// The compiler (vendored from Oxc 0.158.0) gives a token to each place of its output that it took from the
/// source, with the place of that source: each statement, call, JSX element and name inside a compiled function,
/// all code of a function that it did not compile, and the code of an outlined `_temp` function (the place in
/// the function where the app wrote the callback). The code that it writes itself has no token: the import of
/// `react/compiler-runtime` at the top of the file, the memo cache call `const $ = _c(n)`, the tests of the
/// slots `if ($[0] !== x || $[1] !== y)`, the stores `$[0] = x`, `} else {`, and the `return` and the `}` of an
/// outlined arrow function.
///
/// Only Rolldown reads this map: it joins it to the maps of its later steps. Its lookup (`TokenLookup` of
/// `rolldown_sourcemap`) gives a place the token at that place, else the last token before it on its line, else
/// the first token of the line. A line with no token stays with no source. On a line with tokens, the code of
/// the compiler would get the place of other code: the code before the first token gets the place of that token,
/// and code after a token gets the place of that token. So the step adds a token with no source, and changes no
/// token of the compiler:
/// - at the first character of each line whose first token is after it (`if ($[0] !== x)`, whose first token
///   is the dependency `x`);
/// - at each read or write of a memo cache (`$[1]` in `$[0] !== x || $[1] !== y`) that has no token of its own,
///   so that it does not get the place of the dependency `x` before it. A memo cache is the name that a line
///   `const <name> = <c>(<n>);` declares, where `<c>` is the local name of the import of `c` from
///   `react/compiler-runtime`.
///
/// A name that the compiler's code reads (the `x` of `$[0] !== x`) keeps the place that the compiler gives it:
/// the place of the source code that uses it.
fn module_map(json: &str, id: &str, source: &str, compiled: &str) -> Result<oxc_sourcemap::SourceMap<'static>, String> {
    let map = oxc_sourcemap::SourceMap::from_json_string(json).map_err(|e| format!("the compiler's source map cannot be read: {e}"))?;
    let mut tokens: Vec<oxc_sourcemap::Token> = map.get_tokens().collect();
    tokens.sort_by_key(|t| (t.get_dst_line(), t.get_dst_col()));
    let caches = memo_caches(compiled);
    let mut builder = oxc_sourcemap::SourceMapBuilder::default();
    let source_id = builder.set_source_and_content(id, source);
    let mut next = tokens.iter().peekable();
    for (line, text) in (0..).zip(compiled.split('\n')) {
        let mut line_tokens: Vec<&oxc_sourcemap::Token> = Vec::new();
        while let Some(token) = next.next_if(|t| t.get_dst_line() == line) {
            line_tokens.push(token);
        }
        // The columns of the code that has no source: the line's code start (the compiler indents with tabs, so
        // the byte count of the white space is its UTF-16 count), and each use of a memo cache.
        let code_start = u32::try_from(text.len() - text.trim_start().len()).unwrap_or(u32::MAX);
        let mut no_source: Vec<u32> = cache_uses(text, &caches);
        if line_tokens.first().is_some_and(|t| t.get_dst_col() > code_start) {
            no_source.push(code_start);
        }
        no_source.retain(|column| line_tokens.iter().all(|t| t.get_dst_col() != *column));
        no_source.sort_unstable();
        no_source.dedup();
        let mut extra = no_source.into_iter().peekable();
        for token in line_tokens {
            while let Some(column) = extra.next_if(|column| *column < token.get_dst_col()) {
                builder.add_token(line, column, 0, 0, None, None);
            }
            let name = token.get_name_id().and_then(|n| map.get_name(n)).map(|n| builder.add_name(n));
            let src = token.get_source_id().map(|_| source_id);
            builder.add_token(line, token.get_dst_col(), token.get_src_line(), token.get_src_col(), src, name);
        }
        for column in extra {
            builder.add_token(line, column, 0, 0, None, None);
        }
    }
    Ok(builder.into_sourcemap().into_owned())
}

/// Whether `code` is a Flow file: a `@flow` or `@noflow` pragma (`@flow strict` too) in a comment before the
/// first code, as Flow reads its pragma. A BOM and a `#!` line come first, and the directives of the prologue
/// (`'use strict'`) are no code. The text `@flow` in a string, in an import (`@flowjs/flow.js`) or in a comment
/// after code is no pragma.
///
/// The native build's Flow strip keeps a wider test (`@flow` anywhere in a `.js` file): to strip a file that
/// has no Flow types changes nothing, and a Flow file that the strip did not read is a syntax error. The native
/// build does not give the compiler a module that the strip reads either (`native::compile`): it counts it as a
/// Flow file ([`Step::flow`]).
pub(crate) fn has_flow_pragma(code: &str) -> bool {
    let mut rest = code.strip_prefix('\u{feff}').unwrap_or(code);
    if rest.starts_with("#!") {
        rest = rest.find('\n').map_or("", |end| &rest[end..]);
    }
    loop {
        rest = rest.trim_start();
        if let Some(after) = skip_directive(rest) {
            rest = after;
            continue;
        }
        let (comment, after) = if let Some(body) = rest.strip_prefix("//") {
            let end = body.find('\n').unwrap_or(body.len());
            (&body[..end], &body[end..])
        } else if let Some(body) = rest.strip_prefix("/*") {
            // A comment with no end is a syntax error, which the bundler reports.
            let Some(end) = body.find("*/") else { return false };
            (&body[..end], &body[end + 2..])
        } else {
            return false;
        };
        if names_flow(comment) {
            return true;
        }
        rest = after;
    }
}

/// The text after a directive of the prologue at the start of `text` (`'use strict'`, `"use strict";`): a string
/// literal that ends the statement, with a `;`, a line end, a comment, or the end of the text. `None` when `text`
/// does not start with one (a string that more code follows, as `'a' + b`, is code).
fn skip_directive(text: &str) -> Option<&str> {
    let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let mut escaped = false;
    let end = text[1..].char_indices().find_map(|(at, c)| match c {
        '\n' | '\r' => Some(None),
        _ if escaped => {
            escaped = false;
            None
        }
        '\\' => {
            escaped = true;
            None
        }
        _ if c == quote => Some(Some(at + 2)),
        _ => None,
    })??;
    let after = &text[end..];
    let line = after.trim_start_matches([' ', '\t']);
    if let Some(after_semicolon) = line.strip_prefix(';') {
        return Some(after_semicolon);
    }
    let ends = line.is_empty() || line.starts_with(['\n', '\r']) || line.starts_with("//") || line.starts_with("/*");
    ends.then_some(line)
}

/// Whether the comment text `comment` holds the word `@flow` or `@noflow` after a space, a `*` or its start.
fn names_flow(comment: &str) -> bool {
    comment.match_indices('@').any(|(at, _)| {
        let before = comment[..at].chars().next_back();
        let word: String = comment[at + 1..].chars().take_while(|c| is_name_char(*c) || *c == '-').collect();
        before.is_none_or(|c| c.is_whitespace() || c == '*') && matches!(word.as_str(), "flow" | "noflow")
    })
}

/// Whether `c` can be part of a JavaScript name.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The names of the memo caches of the compiled text `compiled`: each `<name>` of a line
/// `const <name> = <c>(<n>);`, where `<c>` is the local name of `c` in the compiler's import of
/// `react/compiler-runtime` (`import { c as _c } from "react/compiler-runtime";`).
fn memo_caches(compiled: &str) -> Vec<&str> {
    let Some(import) = compiled.lines().find(|l| l.starts_with("import {") && l.contains("\"react/compiler-runtime\"")) else {
        return Vec::new();
    };
    let specifiers = import.split_once('{').and_then(|(_, rest)| rest.split_once('}')).map_or("", |(inside, _)| inside);
    let local = specifiers.split(',').map(str::trim).find_map(|s| match s.split_once(" as ") {
        Some(("c", local)) => Some(local.trim()),
        None if s == "c" => Some("c"),
        _ => None,
    });
    let Some(local) = local else { return Vec::new() };
    let mut caches: Vec<&str> = compiled
        .lines()
        .filter_map(|l| {
            let (name, call) = l.trim().strip_prefix("const ")?.split_once(" = ")?;
            let size = call.strip_prefix(local)?.strip_prefix('(')?.strip_suffix(");")?;
            (name.chars().all(is_name_char) && !size.is_empty() && size.chars().all(|c| c.is_ascii_digit())).then_some(name)
        })
        .collect();
    caches.sort_unstable();
    caches.dedup();
    caches
}

/// The columns (UTF-16 units, from 0) of each `<cache>[` on the line `text`, for each name of `caches`.
fn cache_uses(text: &str, caches: &[&str]) -> Vec<u32> {
    let mut columns = Vec::new();
    for cache in caches {
        let pattern = format!("{cache}[");
        for (at, _) in text.match_indices(&pattern) {
            if text[..at].chars().next_back().is_some_and(is_name_char) {
                continue;
            }
            let column = text[..at].encode_utf16().count();
            columns.push(u32::try_from(column).unwrap_or(u32::MAX));
        }
    }
    columns
}

/// What the step found, file by file, in the order in which Rolldown called the hook.
#[derive(Debug, Default)]
struct Tally {
    compiled: u64,
    unchanged: u64,
    already_compiled: u64,
    opted_out: u64,
    flow: u64,
    cache_hits: u64,
    cache_misses: u64,
    skipped: Vec<SkippedFunction>,
    notes: Vec<SkippedFunction>,
    failed: Vec<FailedFile>,
    /// Each module id and hash of its text that the step counted since the report was last taken.
    read: std::collections::HashSet<(String, u64)>,
}

/// A hash of a module's text, to know a text that the step read before in the same report.
fn text_hash(code: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut hasher);
    hasher.finish()
}

impl Tally {
    /// Adds the counts of one module (`found`, which has no `read` of its own).
    fn merge(&mut self, found: Tally) {
        let Tally { compiled, unchanged, already_compiled, opted_out, flow, cache_hits, cache_misses, skipped, notes, failed, read: _ } =
            found;
        self.compiled += compiled;
        self.unchanged += unchanged;
        self.already_compiled += already_compiled;
        self.opted_out += opted_out;
        self.flow += flow;
        self.cache_hits += cache_hits;
        self.cache_misses += cache_misses;
        self.skipped.extend(skipped);
        self.notes.extend(notes);
        self.failed.extend(failed);
    }

    fn add(&mut self, file: &str, source: &str, insertions: &Insertions, skipped: Vec<Skipped>, notes: Vec<Skipped>, opted_out: usize) {
        self.skipped.extend(skipped.into_iter().map(|s| function(file, source, insertions, s)));
        self.notes.extend(notes.into_iter().map(|s| function(file, source, insertions, s)));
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
    /// The canonical root of the app's `react` package.
    react: Option<PathBuf>,
    /// The canonical root of the `react` package that each directory of a compiled file finds.
    react_of_dir: Mutex<BTreeMap<PathBuf, Option<PathBuf>>>,
    /// The cache of the build, when it has one.
    cache: Option<Arc<Cache>>,
    /// The bounds of the compiler's counters: [`Bounds::SAFE`]; a test gives low ones.
    bounds: Bounds,
    /// The compiles that run now, and the report of a slow one.
    watch: CompileWatch,
    tally: Mutex<Tally>,
}

/// The build that a step is for: it gives the options of the compiler that differ between the builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Build {
    /// The web build.
    Web,
    /// The native build.
    Native,
    /// The web build of dev mode: the options of `Web`, so the two builds share the entries of the cache.
    WebDev,
    /// The native build of dev mode: the options of `Native`, with a key of its own ([`Build::key_text`]).
    NativeDev,
}

impl Build {
    /// The compiler's options in this build. The step compiles with them, and the id text names them all
    /// ([`options_text`]), so a build id changes when an option changes.
    ///
    /// - `jsx_in_js`: [`syntax::JSX_IN_JS`] in both builds. The compiler must read a file as the bundler does: JSX in
    ///   `.js`, not in `.mjs` or `.cjs` (`crate::syntax`, which also tests that the two agree).
    /// - `outlining`: off in the native build, where the worklets transform must find each worklet in the place
    ///   where the app wrote it (see [`Outlining`]).
    pub(crate) fn options(self) -> Options {
        match self {
            Build::Web | Build::WebDev => Options { jsx_in_js: syntax::JSX_IN_JS, outlining: Outlining::On },
            Build::Native | Build::NativeDev => Options { jsx_in_js: syntax::JSX_IN_JS, outlining: Outlining::Off },
        }
    }

    /// Whether the build writes a `'worklet'` directive into each function of an auto-worklet position before the
    /// compiler reads a module that the worklets transform reads after it (`native::compile_marked`): each build, as
    /// each build runs the worklets transform. The id text names it, because it changes the text that the compiler
    /// reads. The web build keeps outlining on: on the web each worklet runs on the JS thread, so a worklet that calls
    /// an outlined function that is no worklet still runs. The flag stays, and the id and key texts keep
    /// `worklet-directives=on`, on purpose: a build id or cache entry of a build that wrote no directives never matches.
    pub(crate) fn worklet_directives(self) -> bool {
        match self {
            Build::Web | Build::WebDev | Build::Native | Build::NativeDev => true,
        }
    }
}

impl Step {
    /// The step for the app `app` (a canonical directory) in the build `build`; `map` when the build makes source
    /// maps; `cache`, the cache of the build ([`cache`]).
    ///
    /// # Errors
    ///
    /// A [`BuildError::Io`] when `<app>/packages` or the app's `node_modules` cannot be read.
    pub(crate) fn new(app: &Path, map: bool, build: Build, cache: Option<Arc<Cache>>) -> Result<Self, BuildError> {
        // The client packages come with the watch (`watched`).
        let packages = source_packages(app, &[])?;
        let react = node_package_root(app, "react").map_err(|(path, source)| BuildError::Io { action: "read", path, source })?;
        // A test of a whole build sets the bounds of its thread to zero (`compiler_bounds`, feature `test-support`).
        #[cfg(feature = "test-support")]
        let bounds = crate::compiler_bounds::current();
        #[cfg(not(feature = "test-support"))]
        let bounds = Bounds::SAFE;
        Ok(Self {
            app: app.to_path_buf(),
            packages,
            map,
            build,
            react,
            react_of_dir: Mutex::new(BTreeMap::new()),
            cache,
            bounds,
            watch: CompileWatch::default(),
            tally: Mutex::new(Tally::default()),
        })
    }

    /// The step with the watch `watch` of the build, which the caller reads (see [`CompileWatch`]). The client packages
    /// of the watch are source too.
    pub(crate) fn watched(self, watch: &CompileWatch) -> Self {
        let mut packages = self.packages;
        add_client_sources(&self.app, &mut packages, &watch.client_packages());
        Self { watch: watch.clone(), packages, ..self }
    }

    /// The step with the bounds `bounds` in place of [`Bounds::SAFE`].
    #[cfg(test)]
    fn with_bounds(self, bounds: Bounds) -> Self {
        Self { bounds, ..self }
    }

    /// The package root that holds `file` with no `node_modules` below it.
    fn package_of(&self, file: &Path) -> Option<(&PathBuf, &String)> {
        self.packages
            .iter()
            .find(|(root, _)| file.strip_prefix(root).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules")))
    }

    /// Whether the module `id` is a script of app or package source (see the module documentation).
    fn is_source(&self, id: &str) -> bool {
        is_source(&self.app, &self.packages, id)
    }

    /// The build that the step is for.
    pub(crate) fn build(&self) -> Build {
        self.build
    }

    /// Whether the compiler reads the module `id` with the text `code`: app or package source that is no Flow
    /// file.
    pub(crate) fn wants(&self, id: &str, code: &str) -> bool {
        self.is_source(id) && !has_flow_pragma(code)
    }

    /// The build reads the module `id` as Flow (the native build's Flow strip), so the compiler does not read it:
    /// when it is app or package source, the report counts it as a Flow file.
    pub(crate) fn flow(&self, id: &str) {
        if self.is_source(id) {
            self.tally.lock().unwrap_or_else(PoisonError::into_inner).flow += 1;
        }
    }

    /// Fails when the `react` package that the directory of the compiled file `path` finds is not the app's:
    /// the file's import of `react/compiler-runtime` resolves from that directory. A file outside the app (a package
    /// that the app links from another directory, an operator package) and a file of a client package pass: the build
    /// resolves their imports of React, the runtime included, from the app (`sources::one_copy_origin`), whatever React
    /// their own directory has.
    ///
    /// # Errors
    ///
    /// [`BuildError::ReactCompilerOtherReact`], or [`BuildError::Io`] when a directory cannot be read.
    fn check_one_react(&self, path: &Path, file: &str) -> Result<(), BuildError> {
        let package_file = self
            .watch
            .client_packages()
            .iter()
            .filter_map(|package| package.dir.canonicalize().ok())
            .any(|dir| crate::sources::in_package_source(&dir, path));
        if crate::sources::one_copy_origin(&self.app, &path.to_string_lossy(), "react/compiler-runtime", package_file).is_some() {
            return Ok(());
        }
        let dir = path.parent().unwrap_or(path);
        let cached = self.react_of_dir.lock().unwrap_or_else(PoisonError::into_inner).get(dir).cloned();
        let found = match cached {
            Some(found) => found,
            None => {
                let found = node_package_root(dir, "react").map_err(|(path, source)| BuildError::Io { action: "read", path, source })?;
                self.react_of_dir.lock().unwrap_or_else(PoisonError::into_inner).insert(dir.to_path_buf(), found.clone());
                found
            }
        };
        if found == self.react {
            return Ok(());
        }
        let describe = |root: &Option<PathBuf>| match root {
            Some(root) => {
                let version = root_version(root, "react").unwrap_or_else(|_| "with no version".into());
                format!("React {version} at {}", path_from(&self.app, root))
            }
            None => "not installed".into(),
        };
        Err(BuildError::ReactCompilerOtherReact { file: file.to_string(), other: describe(&found), app_react: describe(&self.react) })
    }

    /// The name of `file` in the report and for the compiler: as errors name it; a file of a package that the
    /// app links from outside, or of a companion (in the app's `node_modules` or above the app), is named through the
    /// link.
    fn name(&self, file: &Path) -> String {
        if !is_app_code(&self.app, &file.to_string_lossy())
            && let Some((root, name)) = self.package_of(file)
            && let Ok(rest) = file.strip_prefix(root)
        {
            return format!("{name}/{}", rest.to_string_lossy().replace('\\', "/"));
        }
        display(&self.app, file)
    }

    /// Compiles the module `id`. `None`: the step does not read the module (a Flow file is counted), or the
    /// compiler changed nothing, or failed (the caller keeps `code`).
    ///
    /// # Errors
    ///
    /// [`BuildError::ReactCompilerOtherReact`] when the compiled module would import the runtime of another
    /// copy of React than the app's ([`Step::check_one_react`]).
    pub(crate) fn run(&self, id: &str, code: &str) -> Result<Option<Module>, BuildError> {
        self.run_marked(id, code, &Insertions::default())
    }

    /// As [`Step::run`], for a text `code` into which a pass of the build inserted `insertions` (the native
    /// `'worklet'` directives): the report gives each place in the text that the app wrote.
    ///
    /// # Errors
    ///
    /// As [`Step::run`].
    pub(crate) fn run_marked(&self, id: &str, code: &str, insertions: &Insertions) -> Result<Option<Module>, BuildError> {
        if !self.is_source(id) {
            return Ok(None);
        }
        let mut found = Tally::default();
        let module = self.read(id, code, insertions, &mut found)?;
        // The report counts files. A task of the dev engine runs the hook two times on each changed module (its HMR
        // stage, then the rebuild) before the report is taken: the same text of the same module counts once.
        let mut tally = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        if tally.read.insert((id.to_string(), text_hash(code))) {
            tally.merge(found);
        }
        Ok(module)
    }

    /// The body of [`Step::run_marked`] for a source module: what it finds goes into `tally`.
    fn read(&self, id: &str, code: &str, insertions: &Insertions, tally: &mut Tally) -> Result<Option<Module>, BuildError> {
        if has_flow_pragma(code) {
            tally.flow += 1;
            return Ok(None);
        }
        let path = split_query(id).0;
        let file = self.name(Path::new(path));
        let outcome = self.outcome(&file, code, tally);
        if matches!(outcome, Outcome::Compiled { .. }) {
            self.check_one_react(Path::new(path), &file)?;
        }
        match outcome {
            Outcome::Compiled { code: compiled, map, skipped, notes, opted_out } => {
                let map = match map.map(|json| module_map(&json, path, code, &compiled)).transpose() {
                    Ok(map) => map,
                    Err(reason) => {
                        tally.failed.push(FailedFile { file, reason });
                        return Ok(None);
                    }
                };
                tally.compiled += 1;
                tally.add(&file, code, insertions, skipped, notes, opted_out);
                Ok(Some(Module { code: compiled, map }))
            }
            Outcome::Unchanged { skipped, notes, opted_out } => {
                tally.unchanged += 1;
                tally.add(&file, code, insertions, skipped, notes, opted_out);
                Ok(None)
            }
            Outcome::AlreadyCompiled => {
                tally.already_compiled += 1;
                Ok(None)
            }
            Outcome::Failed { reason } => {
                tally.failed.push(FailedFile { file, reason });
                Ok(None)
            }
        }
    }

    /// The compiler's outcome for the file `file` (as the compiler names it) with the text `code`: from the cache when
    /// it has the entry, else from the compiler (and then into the cache). See [`cache`] for what an entry holds.
    fn outcome(&self, file: &str, code: &str, tally: &mut Tally) -> Outcome {
        let input = Input { name: file, source: code, map: self.map, options: self.build.options() };
        let compile = || compile_on_own_stack(&self.bounds, &input, &self.watch).unwrap_or_else(|reason| Outcome::Failed { reason });
        let Some(cache) = &self.cache else { return compile() };
        let key = cache::key(&cache::VERSIONS, &self.build.key_text(), file, self.map, code);
        if let Some(outcome) = cache.get(&key).and_then(Entry::outcome) {
            if cache.is_from_before(&key) {
                tally.cache_hits += 1;
            } else {
                tally.cache_misses += 1;
            }
            return outcome;
        }
        tally.cache_misses += 1;
        cache.compiled(&key);
        match compile_on_own_stack(&self.bounds, &input, &self.watch) {
            // `Entry::new` keeps no outcome outside the safe range (`LIMIT_REASON`): the process writes no entry.
            Ok(outcome) => {
                if let Some(entry) = Entry::new(&key, &outcome) {
                    cache.put(&entry);
                }
                outcome
            }
            // The thread did not run or did not end: no result of the compiler, so nothing to store.
            Err(reason) => Outcome::Failed { reason },
        }
    }

    /// The report, and one warning `react_compiler_failed` for each failed file, sorted by file, then the warning
    /// `react_compiler_cache` when the cache could not read or write a file.
    pub(crate) fn finish(&self) -> (ReactCompilerReport, Vec<Diagnostic>) {
        let tally = std::mem::take(&mut *self.tally.lock().unwrap_or_else(PoisonError::into_inner));
        let Tally {
            compiled,
            unchanged,
            already_compiled,
            opted_out,
            flow,
            cache_hits,
            cache_misses,
            mut skipped,
            mut notes,
            mut failed,
            read: _,
        } = tally;
        skipped.sort();
        notes.sort();
        failed.sort();
        let limited = failed.iter().filter(|f| f.reason.starts_with(LIMIT_REASON)).count();
        // The files outside the safe range get one warning for the operator, not one for each file.
        let restart = (limited > 0).then(|| {
            Diagnostic::new(
                "react_compiler_restart",
                format!(
                    "React Compiler did not compile {limited} files, so they are built as they are: a counter of React Compiler for \
                     the whole process is at half of its range, and past its limit a compile can be wrong. Restart the process."
                ),
            )
        });
        let warnings = failed
            .iter()
            .filter(|f| !f.reason.starts_with(LIMIT_REASON))
            .map(|f| {
                Diagnostic::new(
                    "react_compiler_failed",
                    format!("React Compiler cannot compile the file, so it is built as it is: {}", f.reason),
                )
                .in_file(f.file.clone())
            })
            .chain(restart)
            .chain(self.cache.as_ref().and_then(|cache| cache.warning()))
            .collect();
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let report = ReactCompilerReport {
            state: "on".into(),
            compiler: Some(format!("{COMPILER_CRATE} {COMPILER_VERSION}")),
            compiled_files: compiled,
            unchanged_files: unchanged,
            already_compiled_files: already_compiled,
            failed_files: count(failed.len()),
            flow_files: flow,
            skipped_functions: count(skipped.len()),
            opted_out_functions: opted_out,
            skipped,
            notes,
            failed,
            cache_hits,
            cache_misses,
        };
        (report, warnings)
    }
}

/// Runs the compiler on a thread with a stack of [`COMPILE_STACK`] bytes, and waits for it. While it runs, `watch` has
/// the file, and reports it when the compile is slow. An error when the thread did not start or ended with no result:
/// that is no result of the compiler (the cache does not keep it).
fn compile_on_own_stack(bounds: &Bounds, input: &Input<'_>, watch: &CompileWatch) -> Result<Outcome, String> {
    let _running = watch.begin(input.name);
    let started = Instant::now();
    std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = ferrobase_spawn::thread("react-compiler").stack_size(COMPILE_STACK).spawn_scoped(scope, move || {
            // The receiver waits until the result comes or the thread ends.
            let _ = sender.send(compile_within(bounds, input));
        });
        match worker {
            // The compiler's guard catches a panic, so the thread ends with an outcome.
            Ok(_) => watch.wait(input.name, started, &receiver).ok_or_else(|| "the compiler thread stopped".to_string()),
            Err(error) => Err(format!("cannot start the compiler's thread: {error}")),
        }
    })
}

/// A function of the compiler's result as the report holds it.
fn function(file: &str, source: &str, insertions: &Insertions, skipped: Skipped) -> SkippedFunction {
    let column = |line, column| insertions.original_column(line, char_column(source, line, column));
    let diagnostics: Vec<FunctionDiagnostic> = skipped
        .diagnostics
        .into_iter()
        .map(|d| FunctionDiagnostic { line: d.line, column: column(d.line, d.column), reason: d.reason })
        .collect();
    SkippedFunction {
        file: file.to_string(),
        line: skipped.line,
        column: column(skipped.line, skipped.column),
        reason: diagnostics.first().map_or_default(|d| d.reason.clone()),
        name: skipped.name,
        diagnostics,
    }
}

/// The text that a pass of the build inserted into a file before the compiler read it (the native `'worklet'`
/// directives), so that the report can give each place in the text that the app wrote. An insertion has no line
/// end, so the lines do not change; a column after an insertion on its line moves back by its length.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Insertions(Vec<Insertion>);

/// One insertion: on line `line` (from 1), at the column `column` (from 1, in characters) of the text with the
/// insertions, `len` characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Insertion {
    pub(crate) line: u32,
    pub(crate) column: u32,
    pub(crate) len: u32,
}

impl Insertions {
    /// The insertions, in text order.
    pub(crate) fn new(insertions: Vec<Insertion>) -> Self {
        Self(insertions)
    }

    /// The column (from 1, in characters) in the text that the app wrote of the column `column` of line `line` of
    /// the text with the insertions. A column inside an insertion is the place of the insertion. A place of 0
    /// stays 0.
    pub(crate) fn original_column(&self, line: u32, column: u32) -> u32 {
        if line == 0 || column == 0 {
            return column;
        }
        let mut shift = 0;
        for insertion in self.0.iter().filter(|i| i.line == line && i.column <= column) {
            shift += insertion.len.min(column - insertion.column);
        }
        column - shift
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
    use ferrobase_react_compiler::Counters;

    /// Final pass (Task 11): a companion hoisted above the app (`../node_modules/<npm>`) is source by the normalized
    /// path, the form of a module id that names it through the link.
    #[test]
    fn a_hoisted_companion_is_source_by_its_normalized_path() {
        let workspace = ferrobase_testlog::private_tempdir();
        let root = workspace.path().canonicalize().unwrap();
        let app = root.join("app");
        std::fs::create_dir_all(app.join("app")).unwrap();
        std::fs::create_dir_all(root.join("store/x/routes")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(root.join("store/x"), root.join("node_modules/@acme/x-client")).unwrap();
        let companion = ClientPackage {
            name: "x".into(),
            version: "1.0.0".into(),
            dir: root.join("node_modules/@acme/x-client"),
            companion: Some("@acme/x-client".into()),
            companion_missing: None,
            routes: Some("routes".into()),
            public_routes: None,
            nav: None,
            settings: Vec::new(),
            help: None,
            native_modules: Vec::new(),
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        };
        let mut packages = BTreeMap::new();
        add_client_sources(&app, &mut packages, &[companion]);
        let id = root.join("node_modules/@acme/x-client/routes/index.tsx").display().to_string();
        assert!(packages.contains_key(&root.join("node_modules/@acme/x-client")), "{packages:?}");
        assert!(is_source(&app, &packages, &id), "{packages:?}");
    }

    /// Two components that are no function declarations (a `const` arrow and an arrow in `memo`), each with a
    /// callback that the web build outlines and a memo block with two dependencies, then code that the compiler
    /// does not compile.
    const MAPPED: &str = "import { memo, useState } from 'react'

export const Arrow = ({ title }: { title: string }) => {
    const [n, setN] = useState(0)
    return <p onClick={() => setN((c) => c + 1)}>{title}{n}</p>
}

export const Memoed = memo(({ title }: { title: string }) => {
    const [n, setN] = useState(0)
    return <p onClick={() => setN((c) => c * 2)}>{title}{n}</p>
})

function plain(a: number) {
    return a + 1
}

export const after = 'AFTER'
";

    /// The line and the column (UTF-16 units; all of the text here is ASCII), from 0, of the `nth` (from 0)
    /// `text` of `code`.
    fn place(code: &str, text: &str, nth: usize) -> (u32, u32) {
        let offset = code.match_indices(text).nth(nth).unwrap_or_else(|| panic!("no {nth}. {text:?} in:\n{code}")).0;
        let line = code[..offset].matches('\n').count();
        let column = offset - code[..offset].rfind('\n').map_or(0, |n| n + 1);
        (u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
    }

    /// Each place of the compiled text maps to the place of the source that it came from, or to no source when
    /// the compiler wrote it. The lookup is the one of Rolldown when it joins this map to its own
    /// (`rolldown_sourcemap`'s `TokenLookup`, as `lookup_token_approx`): the token at the place, else the last
    /// token before it on its line, else the first token of the line; nothing on a line with no token.
    #[test]
    fn the_steps_map_gives_the_place_of_the_source_or_no_source() {
        let outcome =
            ferrobase_react_compiler::compile(&Input { name: "app/x.tsx", source: MAPPED, map: true, options: Build::Web.options() });
        let Outcome::Compiled { code, map: Some(json), .. } = outcome else { panic!("{outcome:?}") };
        assert!(code.contains("function _temp(c)") && code.contains("function _temp2(c)"), "the callbacks are not outlined:\n{code}");
        let map = module_map(&json, "/app/app/x.tsx", MAPPED, &code).unwrap();
        assert_eq!(map.get_sources().collect::<Vec<_>>(), ["/app/app/x.tsx"]);
        assert_eq!(map.get_source_contents().collect::<Vec<_>>(), [Some(MAPPED)]);
        let table = map.generate_lookup_table();
        let lookup = |(line, column): (u32, u32)| {
            let token = map.lookup_token_approx(&table, line, column)?;
            token.get_source_id()?;
            Some((token.get_src_line(), token.get_src_col()))
        };
        let source = |text: &str, nth: usize| Some(place(MAPPED, text, nth));
        // What, the text of the compiled code and which one of it (from 0), and the expected place.
        type Case<'a> = (&'a str, &'a str, usize, Option<(u32, u32)>);
        let cases: [Case<'_>; 22] = [
            // The import of the runtime, which the compiler adds at the top of the file.
            ("the runtime import", "import { c as _c }", 0, None),
            ("the import of the app", "import { memo, useState }", 0, source("import { memo", 0)),
            // The `const` arrow component.
            ("the arrow's declaration", "export const Arrow", 0, source("export const Arrow", 0)),
            ("the arrow's memo cache", "const $ = _c(4)", 0, None),
            ("the arrow's hook call", "const [n, setN] = useState(0)", 0, source("const [n, setN]", 0)),
            ("the arrow's first slot test", "if ($[0] === Symbol", 0, None),
            ("the arrow's second slot test", "if ($[1] !== n", 0, None),
            ("the arrow's dependency `n`", "n || $[2]", 0, source("n}</p>", 0)),
            ("the arrow's second dependency's slot", "$[2] !== title", 0, None),
            ("the arrow's dependency `title`", "title) {", 0, source("title}{n}", 0)),
            ("the arrow's slot store", "$[1] = n", 0, None),
            ("the arrow's `else`", "} else {", 0, None),
            // The arrow in `memo`.
            ("the memo's declaration", "export const Memoed", 0, source("export const Memoed", 0)),
            ("the memo's memo cache", "const $ = _c(4)", 1, None),
            ("the memo's hook call", "const [n, setN] = useState(0)", 1, source("const [n, setN]", 1)),
            ("the memo's second dependency's slot", "$[2] !== title", 1, None),
            // Code after the compiled functions, which the compiler did not compile.
            ("an uncompiled function", "function plain", 0, source("function plain", 0)),
            ("its body", "return a + 1", 0, source("return a + 1", 0)),
            ("code after the compiled functions", "export const after", 0, source("export const after", 0)),
            // The outlined callbacks map into the function where the app wrote them.
            ("the arrow's outlined callback", "function _temp(c)", 0, source("(c) => c + 1", 0)),
            ("the memo's outlined callback", "function _temp2(c)", 0, source("(c) => c * 2", 0)),
            ("the memo's callback's body", "c * 2", 0, source("c * 2", 0)),
        ];
        for (what, text, nth, expected) in cases {
            assert_eq!(lookup(place(&code, text, nth)), expected, "{what}: {text:?} in\n{code}");
        }
        // The `return` that the compiler adds to the outlined arrow, and the function's end.
        let (line, _) = place(&code, "return c * 2", 0);
        assert_eq!(lookup((line, 1)), None, "the `return` of _temp2");
        assert_eq!(lookup((line + 1, 0)), None, "the `}}` of _temp2");
    }

    /// The native dev build compiles as the native build does (no outlining, the worklet directives), and has its own
    /// key: its cache entries are not those of production (plan of part 5e, Task 8).
    #[test]
    fn the_native_dev_build_has_the_options_of_the_native_build_and_its_own_key() {
        assert_eq!(Build::NativeDev.options(), Build::Native.options());
        assert!(Build::NativeDev.worklet_directives());
        assert_ne!(Build::NativeDev.key_text(), Build::Native.key_text());
        assert_ne!(Build::NativeDev.key_text(), Build::Web.key_text());
    }

    /// The dev build compiles as the web build does, so the two share the entries of the cache. Both write the
    /// worklet directives (gap G52) and keep outlining on.
    #[test]
    fn the_dev_build_has_the_options_and_the_key_of_the_web_build() {
        assert_eq!(Build::WebDev.options(), Build::Web.options());
        assert_eq!(Build::WebDev.key_text(), Build::Web.key_text());
        assert!(Build::Web.worklet_directives());
        assert!(Build::WebDev.worklet_directives());
        assert_eq!(Build::Web.options().outlining, Outlining::On);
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
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let write = |name: &str, text: &str| {
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        assert_eq!(setting(&root, ReactCompiler::Off).unwrap(), Setting::Off("off (option)"));
        assert_eq!(setting(&root, ReactCompiler::FromApp).unwrap(), Setting::Off("off (no react)"));
        write("node_modules/react/package.json", r#"{"version": "19.3.0"}"#);
        write("node_modules/react/compiler-runtime.js", "exports.c = function (size) {}\n");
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

    /// The React of the app in a temporary directory: `package.json` with `version` (and `exports`, when given),
    /// and each file of `files`.
    fn react_app(version: &str, exports: Option<&str>, files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let react = root.join("node_modules/react");
        std::fs::create_dir_all(react.join("cjs")).unwrap();
        let exports = exports.map_or(String::new(), |e| format!(", \"exports\": {e}"));
        std::fs::write(react.join("package.json"), format!("{{\"name\": \"react\", \"version\": \"{version}\"{exports}}}")).unwrap();
        for (name, text) in files {
            std::fs::write(react.join(name), text).unwrap();
        }
        (dir, root)
    }

    /// React 19's `exports` map and files: `compiler-runtime.js` chooses a build in `cjs/`, which defines `c`.
    const REACT_19_EXPORTS: &str =
        r#"{".": "./index.js", "./compiler-runtime": {"react-server": "./compiler-runtime.js", "default": "./compiler-runtime.js"}}"#;
    const RUNTIME_ENTRY: &str = "'use strict';\nif (process.env.NODE_ENV === 'production') {\n  module.exports = require('./cjs/react-compiler-runtime.production.js');\n} else {\n  module.exports = require('./cjs/react-compiler-runtime.development.js');\n}\n";
    const RUNTIME_BUILD: &str = "'use strict';\nvar ReactSharedInternals = require('react').__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;\nexports.c = function (size) {\n  return ReactSharedInternals.H.useMemoCache(size);\n};\n";

    /// The check is that the runtime exists with the export `c`, and the version: 18 is refused, 19 and an
    /// experimental build with the runtime are accepted, a prerelease of 19 without the runtime is refused with a
    /// message that names the runtime.
    #[test]
    fn the_react_check_reads_the_runtime_and_the_version() {
        let runtime = [
            ("compiler-runtime.js", RUNTIME_ENTRY),
            ("cjs/react-compiler-runtime.production.js", RUNTIME_BUILD),
            ("cjs/react-compiler-runtime.development.js", RUNTIME_BUILD),
        ];
        let check = |version: &str, exports: Option<&str>, files: &[(&str, &str)]| {
            let (_dir, root) = react_app(version, exports, files);
            setting(&root, ReactCompiler::FromApp).map_err(|error| (error.code(), error.to_string()))
        };
        assert_eq!(check("19.3.0", Some(REACT_19_EXPORTS), &runtime), Ok(Setting::On));
        assert_eq!(check("0.0.0-experimental-a1856f3-20260507", Some(REACT_19_EXPORTS), &runtime), Ok(Setting::On));
        assert_eq!(check("19.0.0-rc-3edc000d-20240926", Some(REACT_19_EXPORTS), &runtime), Ok(Setting::On));
        // A runtime that is an ES module.
        assert_eq!(check("19.1.0", None, &[("compiler-runtime.js", "export { c, other as d }\n")]), Ok(Setting::On));
        let refused = |result: Result<Setting, (&'static str, String)>, words: &[&str]| {
            let (code, message) = result.expect_err("the check must refuse");
            assert_eq!(code, "react_compiler_react_version");
            for word in words {
                assert!(message.contains(word), "{word} is not in: {message}");
            }
        };
        refused(check("18.3.1", None, &[]), &["React 18.3.1", "is older than 19"]);
        // React 18 with a runtime module (none exists): still older than 19.
        refused(check("18.3.1", Some(REACT_19_EXPORTS), &runtime), &["is older than 19"]);
        // An early prerelease of 19: no `./compiler-runtime` in `exports`.
        let early = r#"{".": "./index.js", "./jsx-runtime": "./jsx-runtime.js"}"#;
        refused(
            check("19.0.0-beta-26f2496093-20240514", Some(early), &[]),
            &["19.0.0-beta-26f2496093-20240514", "has no module react/compiler-runtime"],
        );
        // An experimental build without the runtime.
        refused(check("0.0.0-experimental-1", None, &[]), &["has no module react/compiler-runtime"]);
        // The module is in `exports` but its file is missing.
        refused(check("19.0.0", Some(REACT_19_EXPORTS), &[]), &["has no module react/compiler-runtime"]);
        // A runtime with no `c`.
        let no_c = [("compiler-runtime.js", RUNTIME_ENTRY), ("cjs/react-compiler-runtime.production.js", "exports.d = 1\n")];
        refused(check("19.0.0", Some(REACT_19_EXPORTS), &no_c), &["no export `c`"]);
        // Each build that the entry chooses must define `c`: a production build with `c` and a development build
        // without it is refused, and the message names the build without it.
        let half = [
            ("compiler-runtime.js", RUNTIME_ENTRY),
            ("cjs/react-compiler-runtime.production.js", RUNTIME_BUILD),
            ("cjs/react-compiler-runtime.development.js", "'use strict';\nexports.d = 1\n"),
        ];
        refused(check("19.0.0", Some(REACT_19_EXPORTS), &half), &["no export `c`", "cjs/react-compiler-runtime.development.js"]);
        refused(check("next", None, &[]), &["is not a version of React 19 or later"]);
    }

    /// The check reads the runtime's syntax, not its text: an `exports.c =` in a comment is no export, and an
    /// `export * from './…'` (one level) gives the exports of the module that it names.
    #[test]
    fn the_runtime_check_follows_a_re_export_and_does_not_read_comments() {
        let check = |files: &[(&str, &str)]| {
            let (_dir, root) = react_app("19.3.0", None, files);
            setting(&root, ReactCompiler::FromApp).map_err(|error| error.to_string())
        };
        let on = Ok(Setting::On);
        assert_eq!(check(&[("compiler-runtime.js", "export * from './impl.js'\n"), ("impl.js", "export function c(size) {}\n")]), on);
        assert_eq!(check(&[("compiler-runtime.js", "export { c } from './impl.js'\n"), ("impl.js", "export const c = 1\n")]), on);
        assert_eq!(check(&[("compiler-runtime.js", "export { d as c } from './impl'\n"), ("impl.js", "export const d = 1\n")]), on);
        let refused = |result: Result<Setting, String>, file: &str| {
            let message = result.expect_err("the check must refuse");
            assert!(message.contains("no export `c`") && message.contains(file), "{message}");
        };
        refused(check(&[("compiler-runtime.js", "// exports.c = function () {}\nexports.d = 1\n")]), "compiler-runtime.js");
        refused(check(&[("compiler-runtime.js", "/* exports.c = f */\nmodule.exports.d = 1\n")]), "compiler-runtime.js");
        refused(check(&[("compiler-runtime.js", "const text = 'exports.c = f'\n")]), "compiler-runtime.js");
        // The module that a re-export names must define `c`; only one level is followed.
        refused(check(&[("compiler-runtime.js", "export * from './impl.js'\n"), ("impl.js", "export const d = 1\n")]), "impl.js");
        refused(
            check(&[
                ("compiler-runtime.js", "export * from './one.js'\n"),
                ("one.js", "export * from './two.js'\n"),
                ("two.js", "export const c = 1\n"),
            ]),
            "one.js",
        );
    }

    /// A runtime module that does not parse is named with the parser's message and place, not as a module with no
    /// export `c`: the entry and a module that it names.
    #[test]
    fn a_runtime_module_that_does_not_parse_is_named_with_the_parser_message() {
        let check = |files: &[(&str, &str)]| {
            let (_dir, root) = react_app("19.3.0", None, files);
            setting(&root, ReactCompiler::FromApp).map_err(|error| error.to_string())
        };
        for (files, file) in [
            (&[("compiler-runtime.js", "exports.c = function (\n")][..], "compiler-runtime.js"),
            (&[("compiler-runtime.js", "export * from './impl.js'\n"), ("impl.js", "export const = 1\n")][..], "impl.js"),
        ] {
            let message = check(files).expect_err("the check must refuse");
            assert!(message.contains("cannot be parsed") && message.contains(file) && message.contains("line "), "{message}");
            assert!(!message.contains("no export `c`"), "{message}");
        }
    }

    #[test]
    fn an_export_c_is_found_in_each_form() {
        for text in [
            "exports.c = function () {}",
            "exports.c=f",
            "module.exports.c = f",
            "'use strict'; 'production' !== process.env.NODE_ENV && (function () { exports.c = function (size) {} })();",
            "export function c(size) {}",
            "export const c = f",
            "const a = 1, b = 2; export { a, b as c }",
        ] {
            assert!(runtime_module(text).unwrap().exports.contains("c"), "{text}");
        }
        for text in [
            "exports.cache = 1",
            "export function cache() {}",
            "const cc = 1, d = 2; export { cc, d }",
            "const c = 1; export { c as d }",
            "const c = 1",
            "// exports.c = 1",
            "",
        ] {
            assert!(!runtime_module(text).unwrap().exports.contains("c"), "{text}");
        }
        let targets = |text: &str| runtime_module(text).unwrap().follows.into_iter().map(|f| (f.target, f.name)).collect::<Vec<_>>();
        let c = |target: &str| (target.to_string(), "c".to_string());
        assert_eq!(
            targets(RUNTIME_ENTRY),
            [c("./cjs/react-compiler-runtime.production.js"), c("./cjs/react-compiler-runtime.development.js")]
        );
        assert_eq!(targets("require('react'); require(\"./x\"); // require('./y')"), [c("./x.js")]);
        assert_eq!(targets("export * from 'pkg'; export * as ns from './ns.js'; export * from '../up.js'"), [c("../up.js")]);
        assert_eq!(targets("export { d as c, e } from './impl.js'"), [("./impl.js".to_string(), "d".to_string())]);
    }

    #[test]
    fn only_a_pragma_in_the_first_comments_makes_a_flow_file() {
        for code in [
            "// @flow\nexport const a = 1",
            "/** @flow strict */\nexport const a = 1",
            "/**\n * Copyright.\n */\n\n// @flow\nexport const a = 1",
            "/* @noflow */\nexport const a = 1",
            "#!/usr/bin/env node\n// @flow\nx",
            "\u{feff}/*\n * @flow\n */\nx",
            "// a\n/*b*/ // @flow\nx",
            // A directive prologue comes before the pragma (as React Native's own files have it).
            "'use strict'\n// @flow\n",
            "\"use strict\";\n/**\n * @flow strict-local\n */\nx",
            "'use strict'; 'other'\n/* @flow */",
            "'a\\'b' // @flow\nx",
        ] {
            assert!(has_flow_pragma(code), "{code:?}");
        }
        for code in [
            "export const note = '@flow'\n",
            "import x from '@flowjs/flow.js'\n",
            "export const a = 1\n// @flow\n",
            // A string that is not a directive is code.
            "'use strict' + x\n// @flow\n",
            "'use strict'.length\n// @flow\n",
            "'no end\n// @flow\n",
            "// @flowtype\nx",
            "// mail a@flow.org\nx",
            "/* @flow",
            "",
        ] {
            assert!(!has_flow_pragma(code), "{code:?}");
        }
    }

    #[test]
    fn a_failed_file_is_in_the_report_and_is_one_warning() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let step = Step::new(&root, true, Build::Web, None).unwrap();
        let broken = root.join("app/b.tsx").display().to_string();
        let other = root.join("app/a.tsx").display().to_string();
        assert!(step.run(&broken, "export const = 1\n").unwrap().is_none());
        let module = step.run(&other, "export function A() {\n    return <p>a</p>\n}\n").unwrap().unwrap();
        let map = module.map.unwrap();
        assert_eq!(map.get_sources().collect::<Vec<_>>(), [other.as_str()]);
        assert!(step.run(&root.join("app/c.ts").display().to_string(), "export const c = 1\n").unwrap().is_none());
        assert!(
            step.run(&root.join("app/d.tsx").display().to_string(), "// @flow\nexport function D() {\n    return <p>d</p>\n}\n")
                .unwrap()
                .is_none()
        );
        let (report, warnings) = step.finish();
        assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files, report.flow_files), (1, 1, 1, 1));
        assert_eq!(report.failed[0].file, "app/b.tsx");
        assert!(report.failed[0].reason.starts_with("cannot parse"), "{:?}", report.failed);
        assert_eq!(warnings.len(), 1);
        assert_eq!((warnings[0].code.as_str(), warnings[0].file.as_deref()), ("react_compiler_failed", Some("app/b.tsx")));
    }

    /// A task of the dev engine runs the hook two times on each changed module (the HMR stage, then the rebuild), and
    /// the report is of the task: a file that the step reads again with the same text, before `finish`, gives the same
    /// module and is not counted again (also not as a cache miss). Another text of the same file counts.
    #[test]
    fn a_file_read_again_with_the_same_text_is_counted_once() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let cache_dir = ferrobase_testlog::private_tempdir();
        let cache = Arc::new(Cache::at(cache_dir.path().to_path_buf(), "cache".into()));
        let step = Step::new(&root, true, Build::Web, Some(cache)).unwrap();
        let a = root.join("app/a.tsx").display().to_string();
        let text = "export function A() {\n    const r = useRef(0)\n    r.current = 1\n    return <p>{r.current}</p>\n}\n";
        let files: Vec<(String, &str)> = [
            ("app/a.tsx", text),
            ("app/b.tsx", "export const = 1\n"),
            ("app/d.ts", "export const d = 1\n"),
            ("app/e.tsx", "// @flow\nexport const e = 1\n"),
        ]
        .into_iter()
        .map(|(name, code)| (root.join(name).display().to_string(), code))
        .collect();
        let read = || -> Vec<Option<String>> { files.iter().map(|(id, code)| step.run(id, code).unwrap().map(|m| m.code)).collect() };
        let first = read();
        let again = read();
        assert_eq!(again, first);
        let (report, warnings) = step.finish();
        assert_eq!(
            (report.compiled_files, report.unchanged_files, report.failed_files, report.flow_files, report.skipped_functions),
            (0, 2, 1, 1, 1),
            "{report:?}"
        );
        assert_eq!((report.cache_hits, report.cache_misses), (0, 3));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        // A new window, and a second text of the same file in it: both texts count.
        step.run(&a, text).unwrap();
        step.run(&a, &text.replace("= 1", "= 2")).unwrap();
        let (report, _) = step.finish();
        assert_eq!((report.unchanged_files, report.skipped_functions), (2, 2), "{report:?}");
    }

    /// The input of `the_compiler_reads_the_source_before_the_typescript_and_jsx_transform` (tests/react_compiler.rs)
    /// fails that test in the wrong order: after the JSX transform, a component that calls no hook is no longer
    /// found, and the compiler changes nothing.
    #[test]
    fn after_the_jsx_transform_a_component_without_hooks_is_not_compiled() {
        let source = "export default function Home(props: { label?: string }) {\n    const text = `${props.label} x`\n    return <Text>{text}</Text>\n}\n";
        let transformed = "import { jsx as _jsx } from 'react/jsx-runtime'\nexport default function Home(props) {\n    const text = `${props.label} x`\n    return _jsx(Text, { children: text })\n}\n";
        let run = |name, source| ferrobase_react_compiler::compile(&Input { name, source, map: false, options: Build::Native.options() });
        assert!(matches!(run("app/index.tsx", source), Outcome::Compiled { .. }));
        assert!(matches!(run("app/index.js", transformed), Outcome::Unchanged { .. }));
    }

    /// A hit gives what a compile gives: the module, its map, the report (skipped functions, notes, a failed file)
    /// and the warnings. The two bundle runs of one build share its cache: a file that the first run compiled is no
    /// hit in the second run (a hit is an entry from before the build); a later build has a hit for each file.
    #[test]
    fn a_hit_gives_what_a_compile_gives_and_an_entry_of_the_same_build_is_no_hit() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let cache_dir = ferrobase_testlog::private_tempdir();
        let files = [
            ("app/a.tsx", "export function A() {\n    const r = useRef(0)\n    r.current = 1\n    return <p>{r.current}</p>\n}\n"),
            ("app/b.tsx", "export const = 1\n"),
            ("app/c.tsx", "export function C({ n }: { n: number }) {\n    const t = `${n} x`\n    return <p>{t}</p>\n}\n"),
            ("app/d.ts", "export const d = 1\n"),
            ("app/e.tsx", "// @flow\nexport const e = 1\n"),
        ];
        let run = |cache: Option<Arc<Cache>>| {
            let step = Step::new(&root, true, Build::Web, cache).unwrap();
            let modules: Vec<Option<(String, Option<String>)>> = files
                .iter()
                .map(|(name, text)| {
                    let module = step.run(&root.join(name).display().to_string(), text).unwrap();
                    module.map(|m| (m.code, m.map.map(|map| map.to_json_string())))
                })
                .collect();
            let (report, warnings) = step.finish();
            (modules, report, warnings)
        };
        let new_build = || Arc::new(Cache::at(cache_dir.path().to_path_buf(), "cache".into()));
        let (modules, plain, warnings) = run(None);
        assert_eq!(
            (plain.compiled_files, plain.unchanged_files, plain.failed_files, plain.flow_files, plain.skipped_functions),
            (1, 2, 1, 1, 1),
            "{plain:?}"
        );
        let build = new_build();
        let strip = |report: &ReactCompilerReport| ReactCompilerReport { cache_hits: 0, cache_misses: 0, ..report.clone() };
        for (what, cache, counts) in
            [("first run", build.clone(), (0, 4)), ("second run of the build", build, (0, 4)), ("later build", new_build(), (4, 0))]
        {
            let (cached_modules, report, cached_warnings) = run(Some(cache));
            assert_eq!((report.cache_hits, report.cache_misses), counts, "{what}");
            assert_eq!(cached_modules, modules, "{what}");
            assert_eq!(strip(&report), plain, "{what}");
            assert_eq!(cached_warnings, warnings, "{what}");
        }
    }

    /// A process outside its safe range (a counter of the compiler is at its bound) does not compile and does not
    /// write a cache entry: the file is built as it is, and the build gives the warning `react_compiler_restart`.
    #[test]
    fn a_process_outside_its_safe_range_does_not_compile_or_write_the_cache_and_says_restart() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let cache_dir = ferrobase_testlog::private_tempdir();
        let component =
            |name: &str| format!("export function {name}({{ n }}: {{ n: number }}) {{\n    const t = [n]\n    return <p>{{t}}</p>\n}}\n");
        let (a, b) = (component("A"), component("B"));
        let new_cache = || Arc::new(Cache::at(cache_dir.path().to_path_buf(), "cache".into()));
        // The file `a` compiles inside the range and has an entry.
        let step = Step::new(&root, false, Build::Web, Some(new_cache())).unwrap();
        assert!(step.run(&root.join("app/a.tsx").display().to_string(), &a).unwrap().is_some());
        // Bounds at zero: each counter is at its bound, so `b` does not compile; `a` is still a hit.
        let none = Counters { value: 0, shape: 0, reference: 0 };
        let step = Step::new(&root, false, Build::Web, Some(new_cache())).unwrap().with_bounds(Bounds::new(none));
        assert!(step.run(&root.join("app/a.tsx").display().to_string(), &a).unwrap().is_some());
        assert!(step.run(&root.join("app/b.tsx").display().to_string(), &b).unwrap().is_none(), "compiled outside the safe range");
        let (report, warnings) = step.finish();
        assert_eq!((report.compiled_files, report.failed_files, report.cache_hits), (1, 1, 1), "{report:?}");
        assert!(report.failed[0].reason.starts_with(ferrobase_react_compiler::LIMIT_REASON), "{:?}", report.failed);
        let codes: Vec<&str> = warnings.iter().map(|w| w.code.as_str()).collect();
        assert_eq!(codes, ["react_compiler_restart"], "{warnings:?}");
        assert!(warnings[0].message.contains("Restart"), "{}", warnings[0].message);
        // The refused file has no entry: the next process (inside its range) compiles it.
        let step = Step::new(&root, false, Build::Web, Some(new_cache())).unwrap();
        assert!(step.run(&root.join("app/a.tsx").display().to_string(), &a).unwrap().is_some());
        assert!(step.run(&root.join("app/b.tsx").display().to_string(), &b).unwrap().is_some());
        let (report, warnings) = step.finish();
        assert_eq!((report.cache_hits, report.cache_misses, report.failed_files), (1, 1, 0), "{report:?}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_file_of_a_linked_package_is_named_through_the_link() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let (app, outside) = (root.join("app"), root.join("outside/widgets"));
        std::fs::create_dir_all(app.join("packages")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, app.join("packages/widgets")).unwrap();
        let step = Step::new(&app, false, Build::Web, None).unwrap();
        let id = outside.join("ui/button.tsx").display().to_string();
        let file = "export function Button() {\n    const ref = useRef(0)\n    ref.current = 1\n    return <p>{ref.current}</p>\n}\n";
        assert!(step.run(&id, file).unwrap().is_none());
        let (report, _) = step.finish();
        assert_eq!(report.unchanged_files, 1, "{report:?}");
        assert_eq!(report.skipped.len(), 1, "{report:?}");
        assert_eq!(report.skipped[0].file, "packages/widgets/ui/button.tsx");
        assert_eq!(step.name(&app.join("app/x.tsx")), "app/x.tsx");
    }

    #[test]
    fn the_step_reads_app_and_package_source_only() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("packages/notes")).unwrap();
        let step = Step::new(&root, false, Build::Web, None).unwrap();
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

    /// The columns of the text with the `'worklet'` directives go back to the text that the app wrote: a column at an
    /// insertion and a column inside its text are the place of the insertion, and a column after the `}` that the
    /// pass adds after a multi-line arrow's expression body moves back by one.
    #[test]
    fn a_column_at_inside_or_after_an_insertion_is_a_column_of_the_app_text() {
        let code = "import { useAnimatedStyle } from 'react-native-reanimated'\nexport function A() {\n    const s = useAnimatedStyle(() => ({\n        x: 1,\n    }), [])\n    return s\n}\n";
        let (marked, insertions) = crate::native::swc::worklet_directives("app/a.tsx", "/app/a.tsx", code).unwrap().unwrap();
        let line = |text: &str, n: usize| text.lines().nth(n - 1).unwrap().to_string();
        let column = |text: &str, n: usize, part: &str| u32::try_from(line(text, n).find(part).unwrap() + 1).unwrap();
        assert_eq!(line(&marked, 3), "    const s = useAnimatedStyle(() => {'worklet';return ({");
        assert_eq!(line(&marked, 5), "    })}, [])");
        let open = Insertion { line: 3, column: column(code, 3, "({"), len: 18 };
        let close = Insertion { line: 5, column: column(code, 5, ", ["), len: 1 };
        assert_eq!(insertions, Insertions::new(vec![open, close]));

        // At an insertion, and inside its text: the place of the insertion.
        assert_eq!(insertions.original_column(3, open.column), open.column);
        assert_eq!(insertions.original_column(3, open.column + 5), open.column);
        assert_eq!(insertions.original_column(3, open.column + open.len - 1), open.column);
        // The first character after it: the character that was at the insertion.
        assert_eq!(insertions.original_column(3, column(&marked, 3, "({")), column(code, 3, "({"));
        // The added `}` and the text after it on its line.
        assert_eq!(insertions.original_column(5, column(&marked, 5, "}, [")), close.column);
        assert_eq!(insertions.original_column(5, column(&marked, 5, "[")), column(code, 5, "["));
        assert_eq!(insertions.original_column(5, column(&marked, 5, "})")), column(code, 5, "})"));
        // Each character that the app wrote, on each line, goes back to its own column.
        for n in 1..=code.lines().count() {
            let app = line(code, n);
            let with: Vec<char> = line(&marked, n).chars().collect();
            let back = |at: usize| insertions.original_column(u32::try_from(n).unwrap(), u32::try_from(at + 1).unwrap());
            let mut at = 0;
            for (i, ch) in app.chars().enumerate() {
                // The next character of the marked line that is this one, after the inserted text.
                while with[at] != ch || back(at) != u32::try_from(i + 1).unwrap() {
                    at += 1;
                    assert!(at < with.len(), "line {n}: column {} of the app text is lost", i + 1);
                }
                at += 1;
            }
        }
    }
}
