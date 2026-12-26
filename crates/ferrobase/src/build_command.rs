//! `ferrobase build`: builds the web app into a directory, builds and checks the schemas and the server
//! code, and reports in a form that a script or an agent can read.
//!
//! What `build` produces: the output in `--out` (`index.html`, `assets/`, the files of `public/`, the server
//! bundle `server/<package>.js` for each package with server code, the chunks that they share, their maps, and
//! `build.json`), and, with
//! `--source-maps <dir>`, the source maps of the web files in that directory. The schemas and the server code are
//! built and loaded in a pool to check them (each runtime must register the same hooks and jobs). The build writes
//! nothing in the app: it checks the generated files of `ferrobase types` (the warning `server_types_stale`, the error
//! `server_fields_stale`).
//!
//! The output contract: stdout holds only the result. Progress, warnings and errors in text go to stderr.
//! Exit 0 for a build, 1 for a failure; the exit code 2 is for a usage error and comes from the argument
//! parser. See `render_report` and `render_failure`.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_build::{
    BuildError, BuildManifest, BuildOptions, Cancel, CompileWatch, Diagnostic, FailedBuild, ReactCompilerReport, SourceMaps,
};

use crate::{app::App, memory, migrate::Outcome};

/// How often the memory limit is checked.
const MEMORY_SAMPLE: Duration = Duration::from_millis(50);

/// The most errors that are reported; the rest is counted.
pub const MAX_ERRORS: usize = 20;

/// The default of `--time-limit`, in seconds.
pub const DEFAULT_TIME_LIMIT_SECONDS: f64 = 600.0;

/// The arguments of `ferrobase build`.
#[derive(Debug, Clone)]
pub struct BuildArgs {
    /// The app directory.
    pub app: PathBuf,
    /// The output directory.
    pub out: PathBuf,
    /// `--data`: build the package set of a data directory with the options of the build of `serve` (see
    /// `data_options`); `source_maps`, `minify` and `react_compiler` are then not read.
    pub data: Option<DataBuild>,
    /// The directory for the source maps; none means no source maps.
    pub source_maps: Option<PathBuf>,
    /// Minify the JavaScript and the CSS.
    pub minify: bool,
    /// The soft memory limit in MB (1 MB is 1,048,576 bytes); none means no limit.
    pub max_memory_mb: Option<u64>,
    /// The time limit in seconds for the whole command; none, or 0, means no limit.
    pub time_limit_seconds: Option<f64>,
    /// Print the result as one JSON object.
    pub json: bool,
    /// Run React Compiler (unless the app's `package.json` turns it off); false with `--no-react-compiler`.
    pub react_compiler: bool,
    /// The React Compiler cache directory (`--cache`); none means no cache.
    pub cache: Option<PathBuf>,
    /// The limit of the check load of the server code in one runtime (`--runtime-load-limit-ms`, as `serve`); none
    /// means the default of `serverCode.runtimeLoadLimitMs`.
    pub runtime_load_limit: Option<Duration>,
    /// The most loaded size of the check load of the server code, in bytes (`--loaded-memory-max-mb`, as `serve`); none
    /// means `serverCode.loadedMemoryMaxMb` of the layers with `data`, else its default.
    pub loaded_memory_max: Option<usize>,
}

/// The data directory of `ferrobase build --data` and the layers of its org, as the open of the org in a shard gets them
/// (plan 9-1, ruling 7).
#[derive(Clone)]
pub struct DataBuild {
    /// The data directory.
    pub dir: PathBuf,
    /// The settings of the supervisor (`--set <key>=<value>`), above all other layers.
    pub set: std::collections::BTreeMap<String, String>,
    /// The env file of the supervisor (`--env-file`); none: no values. The environment of the process is never read.
    pub env_file: Option<PathBuf>,
    /// `--allow-acl`: an access control list on the data directory does not refuse the build, as for `serve`.
    pub allow_acl: bool,
}

/// The keys of `set` only: a value can be a secret.
impl std::fmt::Debug for DataBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataBuild")
            .field("dir", &self.dir)
            .field("set", &self.set.keys().collect::<Vec<_>>())
            .field("env_file", &self.env_file)
            .field("allow_acl", &self.allow_acl)
            .finish()
    }
}

/// What a build did.
#[derive(Debug)]
pub struct BuildReport {
    /// The output directory, as given.
    pub out: PathBuf,
    /// The manifest that was written to `build.json`.
    pub manifest: BuildManifest,
    /// The time of the whole command.
    pub duration: Duration,
    /// The peak resident size of the process, when the platform gives it.
    pub peak_memory_bytes: Option<u64>,
    /// The warnings.
    pub warnings: Vec<Diagnostic>,
    /// What React Compiler did.
    pub react_compiler: ReactCompilerReport,
}

/// Why a build did not finish: one or more errors, the first one first, and what the build had found before them.
#[derive(Debug, Default)]
pub struct BuildFailure {
    /// The errors; there is at least one.
    pub errors: Vec<Diagnostic>,
    /// The warnings until the errors.
    pub warnings: Vec<Diagnostic>,
    /// What React Compiler did until the errors; none when its bundle run did not end. Boxed: the error of a
    /// `Result` stays small.
    pub react_compiler: Option<Box<ReactCompilerReport>>,
}

impl BuildFailure {
    pub(crate) fn one(diagnostic: Diagnostic) -> Self {
        Self { errors: vec![diagnostic], ..Self::default() }
    }

    /// The failure of a build of the build crate, with its warnings and its React Compiler report.
    pub(crate) fn of(failed: Box<FailedBuild>) -> Self {
        let FailedBuild { error, warnings, react_compiler } = *failed;
        Self { errors: error.diagnostics(), warnings, react_compiler: react_compiler.map(Box::new) }
    }
}

/// The most functions that the React Compiler report lists in the JSON and in the text; the rest is counted.
pub const MAX_SKIPPED: usize = 20;

/// The React Compiler report as JSON: the report's fields (`state`, `compiler`, `compiledFiles`, `unchangedFiles`,
/// `alreadyCompiledFiles`, `failedFiles`, `flowFiles`, `skippedFunctions`, `optedOutFunctions`, `skipped`, `notes`,
/// `failed`, `cacheHits`, `cacheMisses`), with at most [`MAX_SKIPPED`] entries in `skipped`, and `omittedSkipped`
/// when some were left out.
pub(crate) fn react_compiler_json(report: &ReactCompilerReport) -> serde_json::Value {
    let mut value = serde_json::to_value(report).unwrap_or_default();
    let omitted = report.skipped.len().saturating_sub(MAX_SKIPPED);
    if omitted > 0
        && let Some(object) = value.as_object_mut()
    {
        if let Some(skipped) = object.get_mut("skipped").and_then(serde_json::Value::as_array_mut) {
            skipped.truncate(MAX_SKIPPED);
        }
        object.insert("omittedSkipped".into(), omitted.into());
    }
    value
}

pub use ferrobase_build::printable;

/// `value` as one line of JSON. The serialiser escapes the C0 characters in a string; this line also escapes DEL, the
/// C1 characters and the format characters of [`ferrobase_build::hides_text`] (for example `\u007f` and `\u009b`),
/// which JSON lets pass, so that no such character of the build data reaches the terminal. It also escapes the line and
/// paragraph separators (U+2028, U+2029), which some readers take as line ends (Review 13 of 5e). A parser reads the
/// same text.
#[must_use]
pub fn json_line(value: &serde_json::Value) -> String {
    // Outside its strings, the serialiser writes none of these characters, so each one here is inside a string. Each
    // one is in the Basic Multilingual Plane, so four hex digits hold it.
    let mut line = value.to_string().chars().fold(String::new(), |mut out, c| {
        if ferrobase_build::hides_text(c) || matches!(c, '\u{2028}' | '\u{2029}') {
            out.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            out.push(c);
        }
        out
    });
    line.push('\n');
    line
}

/// `text` for a terminal or a log: each line [`printable`], and the line ends (`\n`) kept. A message can have more
/// than one line (each difference of the tables, an error that app code throws); each line is escaped as one line.
#[must_use]
pub fn printable_lines(text: &str) -> String {
    text.split('\n').map(printable).collect::<Vec<_>>().join("\n")
}

/// The line `{kind}: {diagnostic}` of a warning or an error, with [`printable_lines`] text.
pub(crate) fn diagnostic_line(kind: &str, diagnostic: &Diagnostic) -> String {
    format!("{kind}: {}\n", printable_lines(&diagnostic.to_string()))
}

/// The React Compiler report as text for a person, one line each: the counts, then each function that the compiler
/// did not compile with its place, name and reason (at most [`MAX_SKIPPED`]; then the number of the others). Nothing
/// when the compiler was off.
pub(crate) fn react_compiler_text(report: &ReactCompilerReport) -> String {
    if report.state != "on" {
        return String::new();
    }
    let mut text = format!(
        "React Compiler: {} files compiled, {} unchanged, {} failed, {} functions not compiled\n",
        report.compiled_files, report.unchanged_files, report.failed_files, report.skipped_functions
    );
    for function in report.skipped.iter().take(MAX_SKIPPED) {
        let name = function.name.as_deref().map_or_default(|name| format!("{}: ", printable(name)));
        let reason = printable(&function.reason.replace('\n', " "));
        let file = printable(&function.file);
        text.push_str(&format!("React Compiler: not compiled: {file}:{}:{}: {name}{reason}\n", function.line, function.column));
    }
    let omitted = report.skipped.len().saturating_sub(MAX_SKIPPED);
    if omitted > 0 {
        text.push_str(&format!("React Compiler: … and {omitted} more functions not compiled\n"));
    }
    text
}

/// Runs the build with its limits and gives the text for stdout and stderr and the exit code.
pub async fn run(args: &BuildArgs) -> Outcome {
    match build(args).await {
        Ok(report) => render_report(args, &report),
        Err(failure) => render_failure(args.json, &failure),
    }
}

/// The step that the build is in, for the message of a limit.
pub(crate) type Step = Arc<Mutex<&'static str>>;

fn set_step(step: &Step, name: &'static str) {
    *step.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = name;
}

fn current_step(step: &Step) -> &'static str {
    *step.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The time limit of `--time-limit`: none for none or 0, and none for a number of seconds that a
/// `Duration` cannot hold (an infinite or a huge number is no limit that can pass).
pub(crate) fn time_limit(seconds: Option<f64>) -> Option<Duration> {
    seconds.filter(|s| *s > 0.0).and_then(|s| Duration::try_from_secs_f64(s).ok())
}

/// The seconds of a time limit for a message, to the millisecond and with no trailing zeros: the number that the
/// user gave (`3.744`), not the nearest binary value of `as_secs_f64` (`3.7439999999999998`). `0` for no limit.
fn seconds_text(limit: Option<Duration>) -> String {
    let millis = limit.map_or(0, |limit| (limit.as_nanos() + 500_000) / 1_000_000);
    let (whole, part) = (millis / 1000, millis % 1000);
    if part == 0 {
        return whole.to_string();
    }
    let fraction = format!("{part:03}");
    format!("{whole}.{}", fraction.trim_end_matches('0'))
}

/// The limits of a build command.
#[derive(Debug, Clone, Default)]
pub(crate) struct Limits {
    /// The time limit of the whole command.
    pub time: Option<Duration>,
    /// The soft memory limit in MB.
    pub memory_mb: Option<u64>,
    /// SIGINT and SIGTERM stop the build as a limit does (see [`Interrupt`]); none: the default action of the signals.
    pub interrupt: Option<Interrupt>,
}

/// SIGINT and SIGTERM, caught from [`Interrupt::listen`] on: the process no longer ends at once on them, so that a
/// command can stop its build and delete its temporary files first.
#[derive(Debug, Clone)]
pub(crate) struct Interrupt {
    /// The name of the first signal that came (`SIGINT` or `SIGTERM`).
    received: tokio::sync::watch::Receiver<Option<&'static str>>,
    /// The number of signals that came.
    count: tokio::sync::watch::Receiver<u32>,
}

impl Interrupt {
    /// Catches SIGINT and SIGTERM from now on, for the rest of the process.
    ///
    /// # Errors
    ///
    /// A signal handler that cannot be installed.
    #[cfg(unix)]
    pub(crate) fn listen() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        let mut int = signal(SignalKind::interrupt())?;
        let mut term = signal(SignalKind::terminate())?;
        let (sender, received) = tokio::sync::watch::channel(None);
        let (counter, count) = tokio::sync::watch::channel(0_u32);
        // The signals of the whole process: a detached task, with no span of its caller (the rule of
        // `ferrobase_log::spawn`). The task lives as long as the process: its handle is dropped, which does not stop it.
        drop(ferrobase_log::spawn_detached(async move {
            // The process keeps the handlers: each later signal is counted, and a command can act on it.
            loop {
                let name = tokio::select! {
                    _ = int.recv() => "SIGINT",
                    _ = term.recv() => "SIGTERM",
                };
                sender.send_if_modified(|first| first.is_none() && first.replace(name).is_none());
                counter.send_modify(|count| *count = count.saturating_add(1));
            }
        }));
        Ok(Self { received, count })
    }

    /// No signal is caught on this platform.
    ///
    /// # Errors
    ///
    /// None.
    #[cfg(not(unix))]
    pub(crate) fn listen() -> std::io::Result<Self> {
        Ok(Self::never())
    }

    /// An interrupt that the caller fires with the returned sender (the name of what stopped it), in place of a signal.
    /// The signals keep their handlers. A dropped sender never fires it.
    pub(crate) fn manual() -> (tokio::sync::watch::Sender<Option<&'static str>>, Self) {
        let (sender, received) = tokio::sync::watch::channel(None);
        let (_, count) = tokio::sync::watch::channel(0);
        (sender, Self { received, count })
    }

    /// No signal ever comes, and the process keeps the default action of the signals.
    #[cfg(any(test, not(unix)))]
    pub(crate) fn never() -> Self {
        // With no sender, `wait` never ends.
        let (_, received) = tokio::sync::watch::channel(None);
        let (_, count) = tokio::sync::watch::channel(0);
        Self { received, count }
    }

    /// Ends when the second signal comes (a stop in order that takes too long: `ferrobase dev` then exits at once).
    pub(crate) async fn second(&mut self) {
        if self.count.wait_for(|count| *count >= 2).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// The name of the first signal that came, if one came.
    pub(crate) fn received(&self) -> Option<&'static str> {
        *self.received.borrow()
    }

    /// The name of the first signal, when it comes.
    pub(crate) async fn wait(&mut self) -> &'static str {
        // The name is copied out of the guard first: the guard of the channel must not live across the next await (the
        // future of `dev`'s change source is `Send`).
        let name = self.received.wait_for(Option::is_some).await.ok().map(|name| name.unwrap_or("a signal"));
        match name {
            Some(name) => name,
            None => std::future::pending().await,
        }
    }
}

/// How long a build task that a limit has stopped may take to finish its current synchronous section and
/// delete its staging directory, before the command reports the limit.
const UNWIND_GRACE: Duration = Duration::from_secs(1);

/// Runs the steps of the build, with the time and memory limits.
///
/// # Errors
///
/// Any error of the steps, or a limit that was passed.
pub async fn build(args: &BuildArgs) -> Result<BuildReport, BuildFailure> {
    build_with(args, None, TypesFirst::Check).await
}

/// What a build does with the generated types of the server code (`ferrobase-env.d.ts`, `ferrobase-fields.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypesFirst {
    /// `ferrobase build`: it checks them and writes nothing in the app.
    Check,
    /// `test-server` with no `--prebuilt`, as `serve` before its own build: it writes the files that are not current
    /// first. A write that fails is a warning, unless the server code then needs the field module.
    Write,
}

/// [`build`], which `interrupt` also stops as a limit does (the code `interrupted`): the steps end and the staging
/// directory is deleted before it returns, and the output is as it was. `types` says whether the generated types are
/// written first; the write is a step of the build, so the interrupt stops it too.
///
/// # Errors
///
/// As [`build`], and `interrupted` when `interrupt` fires first.
pub(crate) async fn build_with(args: &BuildArgs, interrupt: Option<Interrupt>, types: TypesFirst) -> Result<BuildReport, BuildFailure> {
    let started = std::time::Instant::now();
    let limits = Limits { time: time_limit(args.time_limit_seconds), memory_mb: args.max_memory_mb, interrupt };
    let step: Step = Arc::new(Mutex::new("loading the app"));
    let cancel = Cancel::new();
    let watch = CompileWatch::default();
    let task = steps(args.clone(), step.clone(), cancel.clone(), watch.clone(), types);
    let output = run_limited(limits, &step, &cancel, &watch, task).await?;
    Ok(BuildReport {
        out: args.out.clone(),
        manifest: output.manifest,
        duration: started.elapsed(),
        peak_memory_bytes: memory::peak_resident_bytes(),
        warnings: output.warnings,
        react_compiler: output.react_compiler,
    })
}

/// Runs `task`, the steps of a build command, with `limits`; `step` and `cancel` are the task's.
///
/// The steps run in their own task, so that a long step that does not wait (QuickJS, Tailwind, Lightning CSS,
/// hashing) never keeps the limits from being checked: this function waits on the task's handle and on the
/// limits. When a limit wins, it cancels the build's [`Cancel`] token and aborts the task. The build asks the
/// token right before it replaces the output, in the same synchronous section, so the output is never changed
/// after a limit was reported: either the cancel wins and the build ends with `Cancelled` (the staging
/// directory is deleted), or the swap had begun, and the build's own result is the result of the command. A
/// step that waits on a child process (the Hermes compiler) also waits on the token, and kills the child. With
/// `limits.interrupt`, a SIGINT or a SIGTERM stops the build in the same way (the code `interrupted`).
///
/// # Errors
///
/// Any error of the steps, a limit that was passed, or a signal.
pub(crate) async fn run_limited<T: Send + 'static>(
    limits: Limits,
    step: &Step,
    cancel: &Cancel,
    watch: &CompileWatch,
    task: impl Future<Output = Result<T, BuildFailure>> + Send + 'static,
) -> Result<T, BuildFailure> {
    let limit_bytes = match limits.memory_mb {
        Some(mb) if memory::peak_resident_bytes().is_none() => {
            return Err(BuildFailure::one(Diagnostic::new(
                "memory_limit_unsupported",
                format!("--max-memory {mb} cannot be checked: this platform gives no resident size of the process"),
            )));
        }
        Some(mb) => Some(mb.saturating_mul(1024 * 1024)),
        None => None,
    };
    let time_limit = limits.time;
    let mut task = ferrobase_log::spawn(task);
    enum Stopped {
        Time,
        Memory,
        Signal(&'static str),
    }
    let mut interrupt = limits.interrupt.clone();
    let outcome = {
        let deadline = async {
            // A test fires the limit itself (`test_hooks`).
            #[cfg(feature = "test-support")]
            if time_limit.is_some()
                && let Some(fired) = crate::test_hooks::time_limit_on_stdin()
            {
                fired.await;
                return;
            }
            match time_limit {
                Some(limit) => tokio::time::sleep(limit).await,
                None => std::future::pending().await,
            }
        };
        let watchdog = async {
            match limit_bytes {
                Some(limit) => loop {
                    if memory::peak_resident_bytes().is_some_and(|peak| peak > limit) {
                        break;
                    }
                    tokio::time::sleep(MEMORY_SAMPLE).await;
                },
                None => std::future::pending().await,
            }
        };
        let signal = async {
            match interrupt.as_mut() {
                Some(interrupt) => interrupt.wait().await,
                None => std::future::pending().await,
            }
        };
        // The first branch wins a tie: a build that has finished is not a limit.
        tokio::select! {
            biased;
            result = &mut task => Ok(result),
            () = deadline => Err(Stopped::Time),
            () = watchdog => Err(Stopped::Memory),
            name = signal => Err(Stopped::Signal(name)),
        }
    };
    let (finished, stopped) = match outcome {
        Ok(joined) => (Some(joined), None),
        // A limit won. If the build has already begun to replace the output, it is done: its result stands.
        Err(_) if !cancel.cancel() => (Some((&mut task).await), None),
        Err(stopped) => (None, Some(stopped)),
    };
    if let Some(joined) = finished {
        return joined
            .map_err(|error| BuildFailure::one(Diagnostic::new("build_task_failed", format!("the build task stopped: {error}"))))?;
    }
    // The cancel won: the task ends at its next wait or at its swap, and deletes its staging directory. A short
    // grace lets it do that before the command reports (a step that is still in a long section is left to end alone).
    task.abort();
    let _ = tokio::time::timeout(UNWIND_GRACE, &mut task).await;
    let step_name = current_step(step);
    // A compile of one file can take long (a large component with deep nesting): the files that were still compiling
    // tell which.
    let running = watch.running();
    let compiling = if running.is_empty() { String::new() } else { format!("; React Compiler was still compiling {}", running.join(", ")) };
    Err(match stopped {
        Some(Stopped::Memory) => BuildFailure::one(Diagnostic::new(
            "memory_limit",
            format!(
                "the build was stopped while {step_name}: the process used more than the memory limit of {} MB (--max-memory, a soft limit checked every {} ms); the output is as it was{compiling}",
                limits.memory_mb.unwrap_or(0),
                MEMORY_SAMPLE.as_millis()
            ),
        )),
        Some(Stopped::Signal(name)) => BuildFailure::one(Diagnostic::new(
            "interrupted",
            format!("the build was stopped while {step_name}: the process got {name}; the output is as it was{compiling}"),
        )),
        _ => BuildFailure::one(Diagnostic::new(
            "time_limit",
            format!(
                "the build was stopped while {step_name}: it ran longer than the time limit of {} s (--time-limit); the output is as it was{compiling}",
                seconds_text(time_limit)
            ),
        )),
    })
}

/// The steps: the schemas, the server code, the web app.
async fn steps(
    args: BuildArgs,
    step: Step,
    cancel: Cancel,
    watch: CompileWatch,
    types: TypesFirst,
) -> Result<ferrobase_build::WebOutput, BuildFailure> {
    tracing::info!("loading the app");
    // With `--data`, the lock of the data directory is held to the end of the steps: no server starts on it, and no
    // operation changes its set, while the set is built.
    let (app, loaded) = match &args.data {
        Some(data) => {
            let (app, loaded) = load_with_data(&args.app, &args.out, data).await?;
            (app, Some(loaded))
        }
        None => {
            // A build with no data directory writes no schema version; the manager roles are a setting of `serve`.
            let rust = crate::rust_packages::compiled_in().map_err(|e| failure_of(&anyhow::Error::new(e), "app_invalid"))?;
            // No data directory, so no operator rows: an operator package is built at the start that loads it.
            (App::load(&args.app, &crate::core_package::ManagerRoles::NONE, rust).await.map_err(|e| failure_of(&e, "app_invalid"))?, None)
        }
    };
    // The app argument of the bundles: `serve` gives the directory of the loaded app, so a build of `--data` does too.
    let app_argument = if args.data.is_some() { app.dir.clone() } else { args.app.clone() };
    // `TypesFirst::Write` (`test-server`, as `serve`): the generated files are written first, before they are read below.
    let written = (types == TypesFirst::Write).then(|| crate::types_command::write_types_for_serve(&app));
    let not_written = match &written {
        Some(crate::types_command::ServeTypes::NotWritten(error)) => Some(error),
        Some(crate::types_command::ServeTypes::NoServerCode | crate::types_command::ServeTypes::Current) | None => None,
    };
    let types_note = |failure: BuildFailure| match not_written {
        Some(error) => types_not_written(error, &app.dir, failure),
        None => failure,
    };
    // With `TypesFirst::Check`, the build writes nothing in the app: it checks the generated files of `ferrobase types` (spec 6.9). A stale
    // declaration file is a warning (only `tsc` reads it); a stale field module that server code imports is an error
    // of the server module build (it is code of the bundle).
    let fields_modules = crate::types_command::fields_modules(&app).map_err(|e| failure_of(&e, "app_invalid"))?;
    set_step(&step, "loading the server code");
    tracing::info!("loading the server code");
    let loaded_memory_max = args.loaded_memory_max.or_else(|| loaded.as_ref().map(|loaded| loaded.loaded_memory_max_bytes));
    let server_bundle =
        check_server_code(&app, &fields_modules, &app_argument, args.runtime_load_limit, loaded_memory_max).await.map_err(&types_note)?;
    // The same load as `serve`: a bad mail template fails the build before the output is written, and the output (which
    // holds no template) does not change (plan 1e-3, ruling 5).
    crate::backend::load_templates(&app).map_err(|e| failure_of(&e, "mail_template_invalid"))?;
    set_step(&step, "building the web app");
    tracing::info!("building the web app");
    let stale_types = crate::types_command::stale_declaration_warnings(&app, &args.app).map_err(|e| failure_of(&e, "app_invalid"))?;
    crate::backend::set_watch_packages(&watch, &app);
    let mut options = BuildOptions {
        minify: args.minify,
        source_maps: args.source_maps.clone().map_or(SourceMaps::None, SourceMaps::Directory),
        env: ferrobase_build::process_environment(),
        cancel,
        server_fields_modules: fields_modules,
        app_argument: app_argument.to_string_lossy().into_owned(),
        // The one build of the server code: the output gets the modules that the check loaded.
        server_bundle: Some(server_bundle),
        react_compiler: react_compiler_option(args.react_compiler),
        cache: args.cache.clone(),
        watch,
        // No define: the schema version depends on the manager roles, which are a setting of `serve`, so a prebuilt
        // directory cannot hold the version of the server that will serve it. Its client sends no schema version, so the
        // server does not close it for one; it still closes it for its build id (a page of another client build id, and
        // any field-less socket when the generation changes). `serve` builds its own output with the define.
        schema_version: None,
        inputs: None,
    };
    if let Some(loaded) = &loaded {
        data_options(&mut options, &app, loaded)?;
    }
    let mut output = ferrobase_build::build_web_with_report(&app.dir, &args.out, &options)
        .await
        .map_err(|failed| types_note(BuildFailure::of(failed)))?;
    output.warnings.extend(stale_types);
    // The same state passes `serve` with a warning: the build did not need the files.
    if let Some(error) = not_written {
        let command = crate::types_command::types_command_line(&app.dir);
        tracing::warn!("the generated types of the server code could not be written ({error:#}); run `{command}`");
    }
    // The lock of the data directory goes after the output is in place.
    drop(loaded);
    Ok(output)
}

/// What a build of `--data` read from the data directory, beside the app.
struct DataLoaded {
    /// The lock of the data directory, held to the end of the steps: no server starts on it, and no operation changes
    /// its set, while the set is built.
    _lock: crate::DataDirLock,
    /// The manager roles of the layers of the org.
    manager_roles: Vec<String>,
    /// The public env values of the layers of the org ([`crate::public_env`]).
    public_env: ferrobase_build::BuildEnv,
    /// The data directory, whose npm lock the inputs record.
    data: PathBuf,
    /// `serverCode.loadedMemoryMaxMb` of the layers of the org, in bytes: the check load has the limit of the open.
    loaded_memory_max_bytes: usize,
}

/// The app of `--data`: the app `app_dir` with the operator packages that `_packages` of the data directory names and the
/// manager roles of the layers of the org, as the open of the org loads it (`App::load_in`). The layers are those of an
/// open in a shard ([`crate::shard_settings::build_layers`]): the `set` and the env file of the supervisor,
/// `<data>/.env`, `<data>/ferrobase.toml` and the app's `package.json`; the environment of the process is not read.
/// Before the load, the npm store is filled from the lockfile of the database and the module tree is made again, as a
/// start does. A data directory with no database has no operator rows: its set is the base set of the app.
///
/// # Errors
/// `data_dir_locked` when a server holds the directory; the refusals of the layers (`shard_level_key`,
/// `private_target`, a setting that does not read); `package_store_missing` and the other failures of the npm store;
/// the failures of the load of the app.
async fn load_with_data(app_dir: &std::path::Path, out: &std::path::Path, data: &DataBuild) -> Result<(App, DataLoaded), BuildFailure> {
    let dir = data.dir.as_path();
    let read = crate::seed_run::off_the_workers(|| -> anyhow::Result<_> {
        crate::check_data_dir(dir, data.allow_acl)?;
        let lock = crate::lock_data_dir(dir)?;
        let (layers, registry) = crate::shard_settings::build_layers(&data.set, data.env_file.as_deref(), dir, app_dir, out)?;
        Ok((lock, layers, registry))
    });
    let (lock, layers, registry) = read.map_err(|e| refusal_failure(&e, "data_dir_invalid"))?;
    // The manager roles only: auth needs a public URL to load, and the build makes no link.
    let mut auth_layers = layers.clone();
    if !data.set.contains_key("http.publicUrl") {
        auth_layers.flags.push(("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string()));
    }
    let (auth, env_values) = crate::load_auth_settings(auth_layers, &registry).map_err(|e| refusal_failure(&e, "invalid_config"))?;
    let server_code = crate::serve_settings::server_code_of(crate::ServerCodeFlags::default(), &layers, &registry)
        .map_err(|e| refusal_failure(&e, "invalid_config"))?;
    let npm = || crate::npm_source::settings_of(dir, &layers, &registry, &env_values, server_code.fetch_allow_cidr.clone());
    let refilled = crate::npm_source::refill_store(dir, app_dir, npm).await.map_err(|e| failure_of(&e, "package_store_missing"))?;
    if !refilled.fetched.is_empty() {
        tracing::info!(count = refilled.fetched.len(), "npm_store_refilled: the store had no entry of {}", refilled.fetched.join(", "));
    }
    let operator = crate::seed_run::off_the_workers(|| crate::operation::record::operator_rows(dir))
        .map_err(|e| failure_of(&e, "data_dir_invalid"))?;
    let rust = crate::rust_packages::available().map_err(|e| failure_of(&anyhow::Error::new(e), "app_invalid"))?;
    let app = App::load_in(app_dir, dir, &crate::core_package::ManagerRoles::of(&auth), rust, &operator)
        .await
        .map_err(|e| failure_of(&e, "app_invalid"))?;
    let public_env = crate::public_env(&layers);
    let loaded_memory_max_bytes = server_code.pool().runtime.loaded_memory_max_bytes;
    let loaded = DataLoaded { _lock: lock, manager_roles: auth.manager_roles, public_env, data: data.dir.clone(), loaded_memory_max_bytes };
    Ok((app, loaded))
}

/// The failure for an error of the data directory: the code of a [`crate::StartRefusal`] in its chain (such as
/// `data_dir_locked`), or of a [`ferrobase_auth::AuthError`] (such as `invalid_config`), else as [`failure_of`].
fn refusal_failure(error: &anyhow::Error, fallback_code: &str) -> BuildFailure {
    if let Some(refusal) = error.chain().find_map(|cause| cause.downcast_ref::<crate::StartRefusal>()) {
        return BuildFailure::one(Diagnostic::new(refusal.code, refusal.message.clone()));
    }
    // A refusal of the auth settings keeps its code (`invalid_config` for a mistake in the configuration).
    if let Some(refused) = error.chain().find_map(|cause| cause.downcast_ref::<ferrobase_auth::AuthError>()) {
        return BuildFailure::one(Diagnostic::new(refused.code, refused.message.clone()));
    }
    failure_of(error, fallback_code)
}

/// The options of a build of `--data`: those of the build that `serve` makes into `<data>/build` (`crate::build_web`), so
/// that the build id is the same for the same values. No minify, no source maps, React Compiler as the app sets it, the
/// schema version of the app as a define, and the public env values of the layers of the org ([`DataLoaded::public_env`]:
/// the env file of the supervisor, then `<data>/.env`; never the environment of the process). The build also reads the
/// `.env` files of the app, as each build does. The cache stays the one of `--cache`, which changes no output.
/// `build.json` gets the inputs of the set ([`crate::prebuilt_inputs`]), which the open of the org compares.
///
/// # Errors
/// A schema version that cannot be computed, or a package directory that cannot be read.
fn data_options(options: &mut BuildOptions, app: &App, loaded: &DataLoaded) -> Result<(), BuildFailure> {
    options.minify = false;
    options.source_maps = SourceMaps::None;
    options.react_compiler = ferrobase_build::ReactCompiler::FromApp;
    options.env = loaded.public_env.clone();
    options.schema_version = Some(crate::backend::schema_version_of(app).map_err(|e| failure_of(&e, "app_invalid"))?);
    let beside =
        crate::prebuilt_inputs::Beside { manager_roles: &loaded.manager_roles, public_env: &loaded.public_env, data: &loaded.data };
    let inputs = crate::seed_run::off_the_workers(|| crate::prebuilt_inputs::of_app(app, &beside));
    options.inputs = Some(inputs.map_err(|e| failure_of(&e, "app_invalid"))?);
    Ok(())
}

/// The React Compiler option of a build command: the app's setting, or off (`--no-react-compiler`).
pub(crate) fn react_compiler_option(on: bool) -> ferrobase_build::ReactCompiler {
    if on { ferrobase_build::ReactCompiler::FromApp } else { ferrobase_build::ReactCompiler::Off }
}

/// Builds the server code and loads it one time, before the web build writes the output, so that a throw at load, a
/// registration for a collection that the schema does not have, or two loads that differ fail the build and leave the
/// output as it was. It loads with one write runtime and one shared thread: two loads, so that `registration_differs`
/// has two tables to compare. The pool is dropped after the check. This is the one build of the server code: the web
/// build writes the modules that this returns. A package that does not build stops the build here with its errors (the
/// errors of the web bundle then come at the next build).
async fn check_server_code(
    app: &App,
    fields_modules: &std::collections::BTreeMap<String, String>,
    app_argument: &std::path::Path,
    load_limit: Option<Duration>,
    loaded_memory_max: Option<usize>,
) -> Result<ferrobase_build::ServerBundle, BuildFailure> {
    let app_argument = app_argument.to_string_lossy();
    let server = crate::backend::build_server_bundle(app, fields_modules, &app_argument)
        .await
        .0
        .map_err(|error| BuildFailure { errors: error.diagnostics(), ..BuildFailure::default() })?;
    let bundle = crate::backend::bundle_of(app, &server, "build-check").map_err(|e| failure_of(&e, "server_code_invalid"))?;
    crate::backend::check_load(app, bundle, load_limit, loaded_memory_max).await.map_err(|e| failure_of(&e, "server_code_invalid"))?;
    Ok(server)
}

/// The failure of a build whose write of the generated types failed (`TypesFirst::Write`): when the server code needs the
/// field module that was not written (`server_fields_stale`), the error says why and what to run, as `serve` says it
/// (`needs_fields_module`). Another failure stays as it is.
fn types_not_written(error: &anyhow::Error, app: &std::path::Path, failure: BuildFailure) -> BuildFailure {
    if !failure.errors.iter().any(|diagnostic| diagnostic.code == "server_fields_stale") {
        return failure;
    }
    let command = crate::types_command::types_command_line(app);
    let message = format!(
        "the generated types of the server code could not be written ({error:#}), and the server code imports a \
         ferrobase-fields.ts of a package, which is not current. Run `{command}` on a copy of the app that can be \
         written, or serve a build of it with --prebuilt <dir>"
    );
    BuildFailure { errors: vec![Diagnostic::new("server_fields_stale", message)], ..failure }
}

/// The failure for an error of a step: the diagnostics of the build error in its chain, or one diagnostic
/// with `fallback_code` and the whole chain as the message.
fn failure_of(error: &anyhow::Error, fallback_code: &str) -> BuildFailure {
    match error.chain().find_map(|cause| cause.downcast_ref::<BuildError>()) {
        Some(build_error) => BuildFailure { errors: build_error.diagnostics(), ..BuildFailure::default() },
        None => BuildFailure::one(Diagnostic::new(fallback_code, format!("{error:#}"))),
    }
}

/// The result of a build as text. Without `--json`: the output path alone on stdout; on stderr a line for each
/// warning, then the React Compiler lines ([`react_compiler_text`]). With `--json`: one JSON object on stdout: the
/// manifest's fields, then `out`, `durationMs`, `peakMemoryBytes` (left out when the platform gives none),
/// `warnings` and `reactCompiler` ([`react_compiler_json`]); stderr has the warnings.
pub(crate) fn render_report(args: &BuildArgs, report: &BuildReport) -> Outcome {
    let mut stderr: String = report.warnings.iter().map(|w| diagnostic_line("warning", w)).collect();
    if !args.json {
        stderr.push_str(&react_compiler_text(&report.react_compiler));
    }
    let stdout = if args.json {
        let mut object = match serde_json::to_value(&report.manifest) {
            Ok(serde_json::Value::Object(object)) => object,
            _ => serde_json::Map::new(),
        };
        object.insert("out".into(), report.out.display().to_string().into());
        object.insert("durationMs".into(), u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX).into());
        if let Some(bytes) = report.peak_memory_bytes {
            object.insert("peakMemoryBytes".into(), bytes.into());
        }
        object.insert("warnings".into(), serde_json::to_value(&report.warnings).unwrap_or_default());
        object.insert("reactCompiler".into(), react_compiler_json(&report.react_compiler));
        json_line(&serde_json::Value::Object(object))
    } else {
        format!("{}\n", report.out.display())
    };
    Outcome { code: 0, stdout, stderr }
}

/// A failure as text. Stderr has a line for each warning that the build had found, then without `--json` the React
/// Compiler lines ([`react_compiler_text`]) when the compiler's bundle run had ended, then one `error:` line for each
/// error, with `file:line:column:` first when it is known; after `MAX_ERRORS` the rest is counted. With `--json`,
/// stdout also holds one object: `{"error": <the first>}` and, when there is more than one, `"errors"` (the reported
/// ones, the first among them) and, when some were left out, `"omittedErrors"`; then `"warnings"` when there are
/// some and, when the compiler's bundle run had ended, `"reactCompiler"` ([`react_compiler_json`]).
pub(crate) fn render_failure(json: bool, failure: &BuildFailure) -> Outcome {
    // A failure with no diagnostic must still give one, with a code.
    let fallback = [Diagnostic::new("build_failed", "the build failed with no message")];
    let all = if failure.errors.is_empty() { &fallback[..] } else { &failure.errors[..] };
    let shown = &all[..all.len().min(MAX_ERRORS)];
    let omitted = all.len() - shown.len();
    let mut stderr: String = failure.warnings.iter().map(|w| diagnostic_line("warning", w)).collect();
    if let (false, Some(report)) = (json, &failure.react_compiler) {
        stderr.push_str(&react_compiler_text(report));
    }
    stderr.extend(shown.iter().map(|e| diagnostic_line("error", e)));
    if omitted > 0 {
        stderr.push_str(&format!("error: and {omitted} more\n"));
    }
    let stdout = if json {
        let mut object = serde_json::Map::new();
        object.insert("error".into(), serde_json::to_value(&shown[0]).unwrap_or_default());
        if shown.len() > 1 {
            object.insert("errors".into(), serde_json::to_value(shown).unwrap_or_default());
        }
        if omitted > 0 {
            object.insert("omittedErrors".into(), omitted.into());
        }
        if !failure.warnings.is_empty() {
            object.insert("warnings".into(), serde_json::to_value(&failure.warnings).unwrap_or_default());
        }
        if let Some(report) = &failure.react_compiler {
            object.insert("reactCompiler".into(), react_compiler_json(report));
        }
        json_line(&serde_json::Value::Object(object))
    } else {
        String::new()
    };
    Outcome { code: 1, stdout, stderr }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_limit_in_a_message_is_the_number_that_was_given() {
        for (given, text) in [(3.744, "3.744"), (5.0, "5"), (0.02, "0.02"), (1.5, "1.5"), (0.001, "0.001")] {
            assert_eq!(seconds_text(time_limit(Some(given))), text, "{given}");
        }
        assert_eq!(seconds_text(None), "0");
    }

    fn failure(count: usize) -> BuildFailure {
        BuildFailure {
            errors: (0..count).map(|n| Diagnostic::new("c", format!("m{n}")).in_file("a.ts").at(n + 1, 1)).collect(),
            ..BuildFailure::default()
        }
    }

    #[tokio::test]
    async fn an_infinite_or_huge_time_limit_does_not_panic() {
        for seconds in [f64::INFINITY, 1e30, f64::MAX] {
            let args = BuildArgs {
                app: PathBuf::from("/nonexistent-app-directory"),
                out: PathBuf::from("/nonexistent-out-directory/web"),
                data: None,
                source_maps: None,
                minify: true,
                max_memory_mb: None,
                time_limit_seconds: Some(seconds),
                json: true,
                react_compiler: true,
                cache: None,
                runtime_load_limit: None,
                loaded_memory_max: None,
            };
            // The app does not exist: the build fails by its own error, not by a panic and not by a limit.
            let failure = build(&args).await.unwrap_err();
            assert_ne!(failure.errors[0].code, "time_limit", "{seconds}");
        }
    }

    /// A limit that stops a build names each file whose React Compiler compile was still running: one file can take
    /// long (a large component with deep nesting), and the step alone does not tell which one. With no such file, the message is as before.
    #[tokio::test]
    async fn a_time_limit_names_the_files_that_react_compiler_was_compiling() {
        let step: Step = Arc::new(Mutex::new("building the web app"));
        let watch = ferrobase_build::CompileWatch::default();
        let limits = || Limits { time: Some(Duration::from_millis(1)), ..Limits::default() };
        let stopped = |failure: BuildFailure| failure.errors.into_iter().next().map(|e| (e.code, e.message)).unwrap();

        let deep = watch.begin_for_tests("app/deep.tsx");
        let other = watch.begin_for_tests("packages/notes/b.tsx");
        let failure = run_limited::<()>(limits(), &step, &Cancel::new(), &watch, std::future::pending()).await.unwrap_err();
        let (code, message) = stopped(failure);
        assert_eq!(code, "time_limit");
        assert!(message.starts_with("the build was stopped while building the web app: "), "{message}");
        assert!(message.ends_with("; React Compiler was still compiling app/deep.tsx, packages/notes/b.tsx"), "{message}");

        drop((deep, other));
        let failure = run_limited::<()>(limits(), &step, &Cancel::new(), &watch, std::future::pending()).await.unwrap_err();
        let (_, message) = stopped(failure);
        assert!(!message.contains("React Compiler"), "{message}");
    }

    #[test]
    fn a_failure_with_no_diagnostic_gives_a_fallback_and_no_panic() {
        let outcome = render_failure(true, &BuildFailure::default());
        let value: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(value["error"]["code"], "build_failed");
        assert_eq!(outcome.code, 1);
        assert!(outcome.stderr.starts_with("error: "));
        // The error of the web build with an empty list keeps its own code.
        let errors = ferrobase_build::BuildError::Web(vec![]).diagnostics();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, "web_build_failed");
    }

    #[test]
    fn one_error_has_no_errors_array_and_many_are_capped() {
        let one = render_failure(true, &failure(1));
        let value: serde_json::Value = serde_json::from_str(&one.stdout).unwrap();
        assert!(value.get("errors").is_none() && value.get("omittedErrors").is_none());
        assert_eq!(one.stderr, "error: a.ts:1:1: m0\n");
        let many = render_failure(true, &failure(23));
        let value: serde_json::Value = serde_json::from_str(&many.stdout).unwrap();
        assert_eq!(value["errors"].as_array().unwrap().len(), 20);
        assert_eq!(value["omittedErrors"], 3);
        assert_eq!(many.stderr.lines().count(), 21);
        assert!(many.stderr.ends_with("error: and 3 more\n"));
        assert_eq!(many.code, 1);
        assert!(render_failure(false, &failure(2)).stdout.is_empty());
    }

    /// A report with the compiler on and the functions `skipped`.
    fn report_with(skipped: Vec<ferrobase_build::SkippedFunction>) -> ReactCompilerReport {
        ReactCompilerReport { state: "on".into(), skipped_functions: skipped.len() as u64, skipped, ..ReactCompilerReport::default() }
    }

    fn skipped(file: &str, name: Option<&str>, reason: &str) -> ferrobase_build::SkippedFunction {
        ferrobase_build::SkippedFunction {
            file: file.into(),
            line: 3,
            column: 1,
            reason: reason.into(),
            name: name.map(Into::into),
            diagnostics: Vec::new(),
        }
    }

    /// A function with no name (a diagnostic outside each function) has the line `file:line:column: reason`.
    #[test]
    fn a_skipped_function_with_no_name_has_the_place_and_the_reason() {
        let text = react_compiler_text(&report_with(vec![skipped("app/a.tsx", None, "a reason")]));
        assert_eq!(text.lines().nth(1), Some("React Compiler: not compiled: app/a.tsx:3:1: a reason"), "{text}");
    }

    /// The control characters (C0, DEL, C1) of the file, the name and the reason of a function, and of a warning or
    /// an error, are escaped in the text, so that a file name cannot write to the terminal of the operator. In the JSON
    /// the serialiser escapes the C0 characters and [`json_line`] escapes DEL and C1; a parser reads the text as it is.
    #[test]
    fn control_characters_of_build_data_are_escaped_in_the_text_and_kept_in_the_json() {
        let bad = "x\u{1b}[2J\r\t\u{7f}\u{9b}y";
        let report = report_with(vec![skipped(&format!("app/{bad}.tsx"), Some(bad), &format!("line one\n{bad}"))]);
        let escaped = r"x\u{1b}[2J\r\t\u{7f}\u{9b}y";
        let text = react_compiler_text(&report);
        assert_eq!(
            text.lines().nth(1),
            Some(format!("React Compiler: not compiled: app/{escaped}.tsx:3:1: {escaped}: line one {escaped}").as_str()),
            "{text}"
        );
        let warning = Diagnostic::new("w", format!("warned {bad}")).in_file(format!("app/{bad}.tsx")).at(1, 2);
        let error = Diagnostic::new("e", format!("failed {bad}")).in_file(format!("app/{bad}.tsx"));
        let failure = BuildFailure { errors: vec![error], warnings: vec![warning], react_compiler: Some(Box::new(report.clone())) };
        let outcome = render_failure(false, &failure);
        for line in outcome.stderr.lines() {
            assert!(!line.chars().any(char::is_control), "a control character in {line:?}");
        }
        assert!(outcome.stderr.starts_with(&format!("warning: app/{escaped}.tsx:1:2: warned {escaped}\n")), "{}", outcome.stderr);
        assert!(outcome.stderr.ends_with(&format!("error: app/{escaped}.tsx: failed {escaped}\n")), "{}", outcome.stderr);
        let json = render_failure(true, &failure).stdout;
        assert!(!json.trim_end().chars().any(char::is_control), "{json:?}");
        assert!(json.contains(r#""name":"x\u001b[2J\r\t\u007f\u009by""#), "{json}");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["reactCompiler"]["skipped"][0]["name"], bad);
        assert_eq!(value["warnings"][0]["file"], format!("app/{bad}.tsx"));
        assert_eq!(value["error"]["message"], format!("failed {bad}"));
    }

    /// The format characters that change the order of a line or hide text (the bidi controls U+061C, U+200E,
    /// U+200F, U+202A to U+202E, U+2066 to U+2069, and the zero-width characters U+200B to U+200D, U+2060 to
    /// U+2064, U+FEFF) are escaped in the text and in the JSON line: a file named `app/x\u{202E}xst.tsx` must not
    /// show as another name in a build log.
    #[test]
    fn format_characters_that_reorder_or_hide_text_are_escaped() {
        let hidden: Vec<char> = [0x061C, 0x200B, 0x200C, 0x200D, 0x200E, 0x200F]
            .into_iter()
            .chain(0x202A..=0x202E)
            .chain(0x2060..=0x2064)
            .chain(0x2066..=0x2069)
            .chain([0xFEFF])
            .filter_map(char::from_u32)
            .collect();
        for c in &hidden {
            let text = format!("app/x{c}y.tsx");
            assert_eq!(printable(&text), format!("app/x\\u{{{:x}}}y.tsx", u32::from(*c)), "U+{:04X}", u32::from(*c));
            let json = json_line(&serde_json::json!({ "file": text }));
            assert_eq!(json, format!("{{\"file\":\"app/x\\u{:04x}y.tsx\"}}\n", u32::from(*c)), "U+{:04X}", u32::from(*c));
            assert_eq!(serde_json::from_str::<serde_json::Value>(&json).unwrap()["file"], text);
        }
        // Other text outside ASCII stays as it is.
        assert_eq!(printable("app/é-日本-\u{1F600}.tsx"), "app/é-日本-\u{1F600}.tsx");
        let spoof = Diagnostic::new("e", "failed").in_file("app/x\u{202E}xst.tsx");
        let outcome = render_failure(false, &BuildFailure::one(spoof));
        assert_eq!(outcome.stderr, "error: app/x\\u{202e}xst.tsx: failed\n");
    }
}
