//! `ferrobase build`: builds the web app into a directory, builds and checks the schemas and the server
//! code, and reports in a form that a script or an agent can read.
//!
//! What `build` produces: the web output in `--out` (`index.html`, `assets/`, the files of `public/`, and
//! `build.json`), and, with `--source-maps <dir>`, the source maps in that directory. The schemas and the
//! server code of the packages are built and loaded to check them; they are not written (`serve` builds
//! its own).
//!
//! The output contract: stdout holds only the result. Progress, warnings and errors in text go to stderr.
//! Exit 0 for a build, 1 for a failure; the exit code 2 is for a usage error and comes from the argument
//! parser. See [`render`].
use std::{cell::Cell, path::PathBuf, time::Duration};

use ferrobase_build::{BuildError, BuildManifest, BuildOptions, Diagnostic, SourceMaps};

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
    fn one(diagnostic: Diagnostic) -> Self {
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
type Step = Cell<&'static str>;

/// Runs the steps of the build, with the time and memory limits. A limit drops the future of the build, so
/// that the temporary directory of the output writer is deleted before this function returns and the output
/// is as it was. A limit is checked when the build waits (reading, writing, Rolldown's tasks); the build
/// code in QuickJS has its own limits.
///
/// # Errors
///
/// Any error of the steps, or a limit that was passed.
pub async fn build(args: &BuildArgs) -> Result<BuildReport, BuildFailure> {
    let started = std::time::Instant::now();
    let limit_bytes = match args.max_memory_mb {
        Some(mb) if memory::peak_resident_bytes().is_none() => {
            return Err(BuildFailure::one(Diagnostic::new(
                "memory_limit_unsupported",
                format!("--max-memory {mb} cannot be checked: this platform gives no resident size of the process"),
            )));
        }
        Some(mb) => Some(mb.saturating_mul(1024 * 1024)),
        None => None,
    };
    let time_limit = args.time_limit_seconds.filter(|s| *s > 0.0).map(Duration::from_secs_f64);
    let step: Step = Cell::new("loading the app");
    enum Stopped {
        Time,
        Memory,
    }
    let outcome = {
        let work = steps(args, &step);
        tokio::pin!(work);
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
        // The first branch wins a tie: a build that has finished is not a limit. When a limit wins, `work` is
        // dropped at the end of this block, which runs the cleanup of the output writer.
        tokio::select! {
            biased;
            result = &mut work => Ok(result),
            () = deadline => Err(Stopped::Time),
            () = watchdog => Err(Stopped::Memory),
        }
    };
    match outcome {
        Ok(Ok(output)) => Ok(BuildReport {
            out: args.out.clone(),
            manifest: output.manifest,
            duration: started.elapsed(),
            peak_memory_bytes: memory::peak_resident_bytes(),
            warnings: output.warnings,
        }),
        Ok(Err(failure)) => Err(failure),
        Err(Stopped::Time) => Err(BuildFailure::one(Diagnostic::new(
            "time_limit",
            format!(
                "the build was stopped while {}: it ran longer than the time limit of {} s (--time-limit); the output is as it was",
                step.get(),
                time_limit.map_or(0.0, |l| l.as_secs_f64())
            ),
        ))),
        Err(Stopped::Memory) => Err(BuildFailure::one(Diagnostic::new(
            "memory_limit",
            format!(
                "the build was stopped while {}: the process used more than the memory limit of {} MB (--max-memory, a soft limit checked every {} ms); the output is as it was",
                step.get(),
                args.max_memory_mb.unwrap_or(0),
                MEMORY_SAMPLE.as_millis()
            ),
        ))),
    }
}

/// The steps: the schemas, the server code, the web app.
async fn steps(args: &BuildArgs, step: &Step) -> Result<ferrobase_build::WebOutput, BuildFailure> {
    tracing::info!("loading the app");
    let app = App::load(&args.app).await.map_err(|e| failure_of(&e, "app_invalid"))?;
    step.set("building the server code");
    tracing::info!("building the server code");
    // The bundle is built and loaded to check it; `serve` builds its own, so it is not written.
    crate::build_server(&app).await.map_err(|e| failure_of(&e, "server_code_invalid"))?;
    step.set("building the web app");
    tracing::info!("building the web app");
    let options = BuildOptions {
        minify: args.minify,
        source_maps: args.source_maps.clone().map_or(SourceMaps::None, SourceMaps::Directory),
        env: ferrobase_build::process_environment(),
    };
    ferrobase_build::build_web(&app.dir, &args.out, &options).await.map_err(|error| BuildFailure { errors: error.diagnostics() })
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
fn render_failure(json: bool, failure: &BuildFailure) -> Outcome {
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

    fn failure(count: usize) -> BuildFailure {
        BuildFailure { errors: (0..count).map(|n| Diagnostic::new("c", format!("m{n}")).in_file("a.ts").at(n + 1, 1)).collect() }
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
