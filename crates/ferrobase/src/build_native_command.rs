//! `ferrobase build-native`: builds the React Native bundle of an app for iOS or Android into a directory:
//! `bundle.hbc` (Hermes bytecode from the embedded compiler) or, with `--plain-js`, `bundle.js`, the
//! assets, and `native.json`.
//!
//! The output contract is that of `ferrobase build` (`crate::build_command`): stdout holds only the
//! result, the output path or with `--json` one object `{"bundleId", "platform", "bytecodeVersion",
//! "files", "warnings", "reactCompiler"}`; a failure is `{"error": {code, message, ...}, "warnings", "reactCompiler"?}`
//! with `--json` and an `error:` line on stderr.
//! Exit 0: built. Exit 1: failed, also at the time limit (`--time-limit`, as `ferrobase build`: the code
//! `time_limit`, the output as it was, and a running compiler is killed). Exit 2: a usage error, and a
//! binary with no Hermes compiler that is asked for bytecode.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use ferrobase_build::{
    Bytecode, Cancel, CompileWatch, Diagnostic, HermesCompiler, NativeFingerprint, NativeOptions, NativeOutput, Platform, UpdateError,
};

use crate::build_command::{
    BuildFailure, Interrupt, Limits, Step, diagnostic_line, json_line, react_compiler_json, react_compiler_option, react_compiler_text,
    render_failure, run_limited, time_limit,
};
use crate::{hermesc, migrate::Outcome};

/// The arguments of `ferrobase build-native`.
#[derive(Debug, Clone)]
pub struct BuildNativeArgs {
    /// The app directory.
    pub app: PathBuf,
    /// The output directory.
    pub out: PathBuf,
    /// The platform of the bundle.
    pub platform: Platform,
    /// Minify the bundle.
    pub minify: bool,
    /// Write plain JavaScript (`bundle.js`) and run no compiler.
    pub plain_js: bool,
    /// The fingerprint text of the app's native code.
    pub fingerprint: Option<String>,
    /// Print the result as one JSON object.
    pub json: bool,
    /// The time limit in seconds for the whole command; none, or 0, means no limit.
    pub time_limit_seconds: Option<f64>,
    /// A test setting: run this compiler, not the embedded one.
    pub hermesc: Option<PathBuf>,
    /// Run React Compiler (unless the app's `package.json` turns it off); false with `--no-react-compiler`.
    pub react_compiler: bool,
    /// The React Compiler cache directory (`--cache`); none means no cache.
    pub cache: Option<PathBuf>,
}

/// Runs the build and gives the text for stdout and stderr and the exit code.
///
/// The embedded compiler is written to a temporary directory that lives for the command (the command
/// has no data directory), and only when the build needs it. SIGINT and SIGTERM are caught before that
/// directory exists: they stop the build as a time limit does, and the directory is deleted on the way out.
pub async fn run(args: &BuildNativeArgs) -> Outcome {
    let interrupt = match Interrupt::listen() {
        Ok(interrupt) => interrupt,
        Err(error) => {
            let message = format!("cannot catch SIGINT and SIGTERM: {error}");
            return render_failure(args.json, &BuildFailure::one(Diagnostic::new("io_error", message)));
        }
    };
    if args.plain_js {
        return run_with(args, None, interrupt).await;
    }
    if let Some(path) = &args.hermesc {
        return run_with(args, Some(HermesCompiler { path: path.clone() }), interrupt).await;
    }
    let dir = match hermesc_dir() {
        Ok(dir) => dir,
        Err(error) => return install_failure(args.json, &anyhow::Error::from(error)),
    };
    match hermesc::install(dir.path()) {
        Ok(compiler) => run_with(args, compiler, interrupt).await,
        Err(error) => install_failure(args.json, &error),
    }
}

/// The temporary directory that the embedded compiler is installed into for one build (mode 0700: the build runs the
/// file, so no other user may replace it).
fn hermesc_dir() -> std::io::Result<tempfile::TempDir> {
    crate::private_temp::private_tempdir("ferrobase-hermesc-")
}

fn install_failure(json: bool, error: &anyhow::Error) -> Outcome {
    let message = format!("cannot install the embedded Hermes compiler: {error:#}");
    render_failure(json, &BuildFailure::one(Diagnostic::new("hermes_install_failed", message)))
}

/// The build with `compiler` (none: the binary has no compiler).
async fn run_with(args: &BuildNativeArgs, compiler: Option<HermesCompiler>, interrupt: Interrupt) -> Outcome {
    let bytecode = match (args.plain_js, compiler) {
        (true, _) => Bytecode::PlainJs,
        (false, Some(compiler)) => Bytecode::Hermes(compiler),
        (false, None) => {
            let failure = BuildFailure::one(Diagnostic::new("no_hermes_compiler", hermesc::NO_COMPILER));
            return Outcome { code: 2, ..render_failure(args.json, &failure) };
        }
    };
    let cancel = Cancel::new();
    let watch = CompileWatch::default();
    let options = NativeOptions {
        platform: args.platform,
        minify: args.minify,
        bytecode,
        fingerprint: args.fingerprint.clone().map(NativeFingerprint::Given),
        env: ferrobase_build::process_environment(),
        cancel: cancel.clone(),
        react_compiler: react_compiler_option(args.react_compiler),
        cache: args.cache.clone(),
        watch: watch.clone(),
        // Only `serve` gives earlier bytecode (Task 15).
        known_bytecode: Vec::new(),
        // The standalone command has no database: its bundle has no schema version, and its client sends none (the server
        // checks only a field that the client sends).
        schema_version: None,
    };
    let (app, out) = (args.app.clone(), args.out.clone());
    // The manifests are read inside the task, so the time limit and SIGINT cover the read. A missing app directory is the
    // error of the build itself (`app_dir_unreadable`): the manifests are read when there is one.
    let task = async move {
        if app.is_dir() {
            crate::backend::watch_packages_at(&options.watch, &app)
                .await
                .map_err(|error| BuildFailure::one(Diagnostic::new("app_invalid", format!("{error:#}"))))?;
        }
        ferrobase_build::build_native_with_report(&app, &out, &options).await.map_err(BuildFailure::of)
    };
    // The build crate reports no finer step, so a limit names this one.
    let step: Step = Arc::new(Mutex::new("building the native bundle"));
    let limits = Limits { time: time_limit(args.time_limit_seconds), memory_mb: None, interrupt: Some(interrupt) };
    match run_limited(limits, &step, &cancel, &watch, task).await {
        Ok(output) => render_output(args, &output),
        Err(failure) => render_failure(args.json, &failure),
    }
}

/// The result as text: the output path, or with `--json` one object (with `updateId`, `warnings` and `reactCompiler`).
/// Each warning is also a `warning:` line on stderr; without `--json` the React Compiler lines follow them, as for
/// `build`. A bundle with a fingerprint that cannot be an update (a path that breaks the grammar of the update id) is
/// a failure with the code of the update error.
fn render_output(args: &BuildNativeArgs, output: &NativeOutput) -> Outcome {
    let update_id = match ferrobase_build::update_id(&output.manifest) {
        Ok(id) => Some(id),
        Err(UpdateError::NoFingerprint) => None,
        Err(error) => return render_failure(args.json, &BuildFailure::one(Diagnostic::new(error.code(), error.to_string()))),
    };
    let mut stderr: String = output.warnings.iter().map(|w| diagnostic_line("warning", w)).collect();
    if !args.json {
        stderr.push_str(&react_compiler_text(&output.react_compiler));
    }
    let stdout = if args.json {
        let value = serde_json::json!({
            "bundleId": output.manifest.bundle_id,
            "updateId": update_id,
            "platform": output.manifest.platform,
            "bytecodeVersion": output.manifest.bytecode_version,
            "files": output.files,
            "warnings": output.warnings,
            "reactCompiler": react_compiler_json(&output.react_compiler),
        });
        json_line(&value)
    } else {
        format!("{}\n", args.out.display())
    };
    Outcome { code: 0, stdout, stderr }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(work: &std::path::Path, plain_js: bool, json: bool) -> BuildNativeArgs {
        BuildNativeArgs {
            app: work.join("no-such-app"),
            out: work.join("native"),
            platform: Platform::Ios,
            minify: true,
            plain_js,
            fingerprint: None,
            json,
            time_limit_seconds: None,
            hermesc: None,
            react_compiler: true,
            cache: None,
        }
    }

    #[test]
    fn the_directory_of_the_installed_compiler_is_private() {
        let dir = hermesc_dir().unwrap();
        assert_eq!(crate::private_temp::mode_of(dir.path()), 0o700);
    }

    #[tokio::test]
    async fn a_binary_with_no_compiler_refuses_bytecode_and_names_the_script() {
        let work = ferrobase_testlog::private_tempdir();
        let outcome = run_with(&args(work.path(), false, false), None, Interrupt::never()).await;
        assert_eq!(outcome.code, 2);
        assert!(outcome.stdout.is_empty());
        assert_eq!(
            outcome.stderr,
            "error: this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again, or use --plain-js\n"
        );
        let outcome = run_with(&args(work.path(), false, true), None, Interrupt::never()).await;
        assert_eq!(outcome.code, 2);
        let value: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(value["error"]["code"], "no_hermes_compiler");
        assert_eq!(value["error"]["message"], hermesc::NO_COMPILER);
        assert!(!work.path().join("native").exists());
    }

    #[tokio::test]
    async fn a_binary_with_no_compiler_builds_plain_js() {
        // The app does not exist: the build runs and fails with its own error, not with the refusal.
        let work = ferrobase_testlog::private_tempdir();
        let outcome = run_with(&args(work.path(), true, true), None, Interrupt::never()).await;
        assert_eq!(outcome.code, 1);
        let value: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(value["error"]["code"], "app_dir_unreadable");
    }

    #[tokio::test]
    async fn an_app_whose_manifests_do_not_load_is_app_invalid() {
        // The manifests are read inside the limited task (fix round 4 of Task 4); a failed read keeps its code.
        let work = ferrobase_testlog::private_tempdir();
        let mut args = args(work.path(), true, true);
        args.app = work.path().join("app");
        std::fs::create_dir_all(args.app.join("packages").join("Not A Name")).unwrap();
        let outcome = run_with(&args, None, Interrupt::never()).await;
        let value: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(value["error"]["code"], "app_invalid", "{value}");
        assert!(!work.path().join("native").exists());
    }
}
