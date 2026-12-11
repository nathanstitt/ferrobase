//! `ferrobase build`: builds the web app into a directory, builds and checks the schemas and the server
//! code, and reports in a form that a script or an agent can read.
//!
//! What `build` produces: the output in `--out` (`index.html`, `assets/`, the files of `public/`, the server
//! bundle `server/index.js` with its map `server/index.js.map`, and `build.json`), and, with
//! `--source-maps <dir>`, the source maps of the web files in that directory. The server bundle is built, not
//! loaded: the runtime that loads it comes later. The schemas and the hooks of `packages/*/server.ts` are built
//! and loaded to check them; they are not written (`serve` builds its own). The build writes nothing in the app:
//! it checks the generated files of `ferrobase types` (the warning `server_types_stale`, the error
//! `server_fields_stale`).
//!
//! The output contract: stdout holds only the result. Progress, warnings and errors in text go to stderr.
//! Exit 0 for a build, 1 for a failure; the exit code 2 is for a usage error and comes from the argument
//! parser. See [`render`].
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_build::{BuildError, BuildManifest, BuildOptions, Cancel, Diagnostic, SourceMaps};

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
}

/// Why a build did not finish: one or more errors, the first one first.
#[derive(Debug)]
pub struct BuildFailure {
    /// The errors; there is at least one.
    pub errors: Vec<Diagnostic>,
}

impl BuildFailure {
    pub(crate) fn one(diagnostic: Diagnostic) -> Self {
        Self { errors: vec![diagnostic] }
    }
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
        tokio::spawn(async move {
            let name = tokio::select! {
                _ = int.recv() => "SIGINT",
                _ = term.recv() => "SIGTERM",
            };
            let _ = sender.send(Some(name));
            // The process keeps the handlers; later signals are caught and do nothing.
            std::future::pending::<()>().await;
        });
        Ok(Self { received })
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

    /// No signal ever comes, and the process keeps the default action of the signals.
    #[cfg(any(test, not(unix)))]
    pub(crate) fn never() -> Self {
        // With no sender, `wait` never ends.
        let (_, received) = tokio::sync::watch::channel(None);
        Self { received }
    }

    /// The name of the first signal, when it comes.
    async fn wait(&mut self) -> &'static str {
        match self.received.wait_for(Option::is_some).await {
            Ok(name) => name.unwrap_or("a signal"),
            Err(_) => std::future::pending().await,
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
    let started = std::time::Instant::now();
    let limits = Limits { time: time_limit(args.time_limit_seconds), memory_mb: args.max_memory_mb, interrupt: None };
    let step: Step = Arc::new(Mutex::new("loading the app"));
    let cancel = Cancel::new();
    let output = run_limited(limits, &step, &cancel, steps(args.clone(), step.clone(), cancel.clone())).await?;
    Ok(BuildReport {
        out: args.out.clone(),
        manifest: output.manifest,
        duration: started.elapsed(),
        peak_memory_bytes: memory::peak_resident_bytes(),
        warnings: output.warnings,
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
    let mut task = tokio::spawn(task);
    enum Stopped {
        Time,
        Memory,
        Signal(&'static str),
    }
    let mut interrupt = limits.interrupt.clone();
    let outcome = {
        let deadline = async {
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
    Err(match stopped {
        Some(Stopped::Memory) => BuildFailure::one(Diagnostic::new(
            "memory_limit",
            format!(
                "the build was stopped while {step_name}: the process used more than the memory limit of {} MB (--max-memory, a soft limit checked every {} ms); the output is as it was",
                limits.memory_mb.unwrap_or(0),
                MEMORY_SAMPLE.as_millis()
            ),
        )),
        Some(Stopped::Signal(name)) => BuildFailure::one(Diagnostic::new(
            "interrupted",
            format!("the build was stopped while {step_name}: the process got {name}; the output is as it was"),
        )),
        _ => BuildFailure::one(Diagnostic::new(
            "time_limit",
            format!(
                "the build was stopped while {step_name}: it ran longer than the time limit of {} s (--time-limit); the output is as it was",
                seconds_text(time_limit)
            ),
        )),
    })
}

/// The steps: the schemas, the server code, the web app.
async fn steps(args: BuildArgs, step: Step, cancel: Cancel) -> Result<ferrobase_build::WebOutput, BuildFailure> {
    tracing::info!("loading the app");
    let app = App::load(&args.app).await.map_err(|e| failure_of(&e, "app_invalid"))?;
    // The build writes nothing in the app: it checks the generated files of `ferrobase types` (spec 6.9). A stale
    // declaration file is a warning (only `tsc` reads it); a stale field module that server code imports is an error
    // of the server module build (it is code of the bundle).
    let generated = crate::types_command::generated_types(&app).map_err(|e| failure_of(&e, "app_invalid"))?;
    set_step(&step, "loading the server code");
    tracing::info!("loading the server code");
    let server_module = check_server_code(&app, &generated.fields, &args.app).await?;
    set_step(&step, "building the web app");
    tracing::info!("building the web app");
    let stale_types = crate::types_command::stale_declaration_warning(&app.dir, &generated.env, &args.app);
    let options = BuildOptions {
        minify: args.minify,
        source_maps: args.source_maps.clone().map_or(SourceMaps::None, SourceMaps::Directory),
        env: ferrobase_build::process_environment(),
        cancel,
        server_fields_module: Some(generated.fields),
        app_argument: args.app.to_string_lossy().into_owned(),
        // The one build of the server module: the output gets the module that the check loaded.
        server_module: Some(server_module),
    };
    let mut output =
        ferrobase_build::build_web(&app.dir, &args.out, &options).await.map_err(|error| BuildFailure { errors: error.diagnostics() })?;
    output.warnings.extend(stale_types);
    Ok(output)
}

/// Builds the server module and loads it one time, before the web build writes the output, so that a throw at load, a
/// registration for a collection that the schema does not have, or two loads that differ fail the build and leave the
/// output as it was. It loads with one write runtime and one shared thread: two loads, so that `registration_differs`
/// has two tables to compare. The pool is dropped after the check. This is the one build of the server module: the web
/// build writes the module that this returns. A module that does not build stops the build here with its errors (the
/// errors of the web bundle then come at the next build).
async fn check_server_code(app: &App, fields: &str, app_argument: &std::path::Path) -> Result<ferrobase_build::ServerModule, BuildFailure> {
    let app_argument = app_argument.to_string_lossy();
    let inputs = ferrobase_build::ServerModuleInputs { fields_module: Some(fields), app_argument: &app_argument };
    let module =
        ferrobase_build::build_server_module_with(&app.dir, inputs).await.map_err(|error| BuildFailure { errors: error.diagnostics() })?;
    let bundle = ferrobase_js::Bundle { code: module.code.clone(), map: Some(module.map.clone()), build_id: "build-check".to_string() };
    // The check of the build loads the bundle and runs no write. It has one server session all the same: the pool
    // refuses a bundle with jobs or `after` hooks and none (review 8 of 3a, item 3).
    let settings =
        ferrobase_js::PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..ferrobase_js::PoolSettings::default() };
    let pool = crate::start_pool(bundle, app.schema.clone(), settings).await.map_err(|e| failure_of(&e, "server_code_invalid"))?;
    tokio::task::spawn_blocking(move || drop(pool)).await.map_err(|error| {
        BuildFailure::one(Diagnostic::new("build_task_failed", format!("the check of the server code stopped: {error}")))
    })?;
    Ok(module)
}

/// The failure for an error of a step: the diagnostics of the build error in its chain, or one diagnostic
/// with `fallback_code` and the whole chain as the message.
fn failure_of(error: &anyhow::Error, fallback_code: &str) -> BuildFailure {
    match error.chain().find_map(|cause| cause.downcast_ref::<BuildError>()) {
        Some(build_error) => BuildFailure { errors: build_error.diagnostics() },
        None => BuildFailure::one(Diagnostic::new(fallback_code, format!("{error:#}"))),
    }
}

/// The result of a build as text. Without `--json`: the output path alone on stdout and a line for each
/// warning on stderr. With `--json`: one JSON object on stdout: the manifest's fields, then `out`,
/// `durationMs`, `peakMemoryBytes` (left out when the platform gives none) and `warnings`.
fn render_report(args: &BuildArgs, report: &BuildReport) -> Outcome {
    let stderr: String = report.warnings.iter().map(|w| format!("warning: {w}\n")).collect();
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
        format!("{}\n", serde_json::Value::Object(object))
    } else {
        format!("{}\n", report.out.display())
    };
    Outcome { code: 0, stdout, stderr }
}

/// A failure as text. Each error is one `error:` line on stderr, with `file:line:column:` first when it is
/// known; after `MAX_ERRORS` the rest is counted. With `--json`, stdout also holds one object:
/// `{"error": <the first>}` and, when there is more than one, `"errors"` (the reported ones, the first among
/// them) and, when some were left out, `"omittedErrors"`.
pub(crate) fn render_failure(json: bool, failure: &BuildFailure) -> Outcome {
    // A failure with no diagnostic must still give one, with a code.
    let fallback = [Diagnostic::new("build_failed", "the build failed with no message")];
    let all = if failure.errors.is_empty() { &fallback[..] } else { &failure.errors[..] };
    let shown = &all[..all.len().min(MAX_ERRORS)];
    let omitted = all.len() - shown.len();
    let mut stderr: String = shown.iter().map(|e| format!("error: {e}\n")).collect();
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
        format!("{}\n", serde_json::Value::Object(object))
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
        BuildFailure { errors: (0..count).map(|n| Diagnostic::new("c", format!("m{n}")).in_file("a.ts").at(n + 1, 1)).collect() }
    }

    #[tokio::test]
    async fn an_infinite_or_huge_time_limit_does_not_panic() {
        for seconds in [f64::INFINITY, 1e30, f64::MAX] {
            let args = BuildArgs {
                app: PathBuf::from("/nonexistent-app-directory"),
                out: PathBuf::from("/nonexistent-out-directory/web"),
                source_maps: None,
                minify: true,
                max_memory_mb: None,
                time_limit_seconds: Some(seconds),
                json: true,
            };
            // The app does not exist: the build fails by its own error, not by a panic and not by a limit.
            let failure = build(&args).await.unwrap_err();
            assert_ne!(failure.errors[0].code, "time_limit", "{seconds}");
        }
    }

    #[test]
    fn a_failure_with_no_diagnostic_gives_a_fallback_and_no_panic() {
        let outcome = render_failure(true, &BuildFailure { errors: vec![] });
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
}
