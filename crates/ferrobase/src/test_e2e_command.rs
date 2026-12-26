//! `ferrobase test e2e` (plan test-e2e, rulings 13, 14 and 22): one web build of the app, then the Playwright of the app
//! project, `<app>/node_modules/.bin/playwright test <the arguments after -->`, with the binary, the app and the build in
//! env (`FERROBASE_BIN`, `FERROBASE_APP`, `FERROBASE_PREBUILT`, and `FERROBASE_PREBUILT_APP`, the realpath of the app
//! of the build). It starts no server: the fixture of
//! `@ferrobase/playwright` starts one test server for each worker, from that build.
//!
//! The build is in a private temporary directory (0700), which the command removes after Playwright ended, also after a
//! signal. Playwright is a child process (`tokio::process::Command`) in the process group of `ferrobase`, with the
//! stdin, stdout and stderr of `ferrobase`, and with the TZ of the caller of `ferrobase` (the engine runs on UTC; see
//! [`crate::utc_zone::caller_zone`]). A SIGTERM of `ferrobase` goes on to Playwright. A SIGINT does not: a Ctrl-C of
//! a terminal reaches the whole process group, so Playwright has it already, and a second SIGINT from `ferrobase` would
//! make Playwright stop at once with no teardown. So a SIGINT to the pid of `ferrobase` alone leaves Playwright to run
//! on. In both cases `ferrobase` waits for the end of Playwright.
//!
//! The exit code is the code of Playwright; when a signal ended Playwright, it is 128 + the signal number, as a shell
//! gives it. A signal during the build stops the build in order and gives 128 + its number, with no Playwright run.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitStatus,
};

use anyhow::Context as _;
use nix::sys::signal::Signal;
use tokio::signal::unix::{Signal as SignalStream, SignalKind, signal};

use crate::{
    build_command::{self, BuildArgs, Interrupt, TypesFirst},
    migrate::Outcome,
};

/// The text of the refusal when the app project has no Playwright (exit 2).
pub const INSTALL_TEXT: &str = "install @playwright/test (or flashwright-test) in the app project";

/// The arguments of `ferrobase test e2e`.
#[derive(Debug, Clone)]
pub struct TestE2eArgs {
    /// The app directory, which is the app project: it has the `node_modules` of Playwright.
    pub app: PathBuf,
    /// The arguments after `--`, for `playwright test`.
    pub playwright: Vec<OsString>,
}

/// The two signals that the command catches for its whole run.
struct Signals {
    int: SignalStream,
    term: SignalStream,
}

/// Runs the command; the outcome holds the exit code.
///
/// # Errors
///
/// The app directory cannot be read, a signal cannot be caught, the build directory cannot be made or removed, or
/// Playwright cannot be started or waited for.
pub async fn run(args: TestE2eArgs) -> anyhow::Result<Outcome> {
    let app = args.app.canonicalize().with_context(|| format!("cannot read the app directory {}", args.app.display()))?;
    let playwright = app.join("node_modules").join(".bin").join("playwright");
    if !playwright.is_file() {
        let path = build_command::printable_lines(&playwright.display().to_string());
        return Ok(Outcome { code: 2, stdout: String::new(), stderr: format!("error: {path} is not there: {INSTALL_TEXT}\n") });
    }
    // The binary that the fixture starts for each worker: this one.
    let binary =
        std::env::current_exe().and_then(|path| path.canonicalize()).context("cannot find the path of the running ferrobase binary")?;
    // Caught from here on, so that a signal during the build stops the build, and the directory goes.
    let mut signals = Signals {
        int: signal(SignalKind::interrupt()).context("cannot catch SIGINT")?,
        term: signal(SignalKind::terminate()).context("cannot catch SIGTERM")?,
    };
    let dir = crate::private_temp::private_tempdir("ferrobase-e2e-build-").context("cannot make the build directory of the run")?;
    let ran = build_and_run(&app, dir.path(), &playwright, &binary, &args.playwright, &mut signals).await;
    // Playwright has ended (or never started), and the build task has ended: nothing writes in the directory now.
    let removed = dir.close().context("cannot remove the build directory of the run");
    match (ran, removed) {
        (Ok(outcome), Ok(())) => Ok(outcome),
        (Ok(outcome), Err(error)) if outcome.code != 0 => {
            tracing::warn!(error = %format!("{error:#}"), "the build directory of the run was not removed");
            Ok(outcome)
        }
        (Ok(_), Err(error)) => Err(error),
        (Err(error), removed) => {
            if let Err(removal) = removed {
                tracing::warn!(error = %format!("{removal:#}"), "the build directory of the run was not removed");
            }
            Err(error)
        }
    }
}

/// The build into `<dir>/web`, then Playwright on it.
async fn build_and_run(
    app: &Path,
    dir: &Path,
    playwright: &Path,
    binary: &Path,
    arguments: &[OsString],
    signals: &mut Signals,
) -> anyhow::Result<Outcome> {
    let web = dir.join("web");
    // The test servers of the run read `serverCode.loadedMemoryMaxMb` from the environment and the `package.json` of the
    // app, so the check load of the build has it too (G148). `dir` holds no configuration of its own.
    let auth = crate::AuthStart { no_config: true, ..crate::AuthStart::default() };
    let layers = crate::serve_settings::layers(dir, Some(app), None, &auth)?;
    let loaded_mb = crate::serve_settings::loaded_memory_max_mb_of(&layers, &crate::serve_settings::registry()?)?;
    // The options of `ferrobase build --app <app> --out <web>`, as the global setup of the fixture runs it.
    let build_args = BuildArgs {
        app: app.to_path_buf(),
        out: web.clone(),
        data: None,
        source_maps: None,
        minify: true,
        max_memory_mb: None,
        time_limit_seconds: Some(build_command::DEFAULT_TIME_LIMIT_SECONDS),
        json: false,
        react_compiler: true,
        cache: None,
        runtime_load_limit: None,
        loaded_memory_max: Some(loaded_mb.saturating_mul(1024 * 1024)),
    };
    let (stop, interrupt) = Interrupt::manual();
    let build = build_command::build_with(&build_args, Some(interrupt), TypesFirst::Check);
    tokio::pin!(build);
    // The signals first: a signal that has come wins over a build that ended in the same poll.
    let first = tokio::select! {
        biased;
        Some(()) = signals.int.recv() => Err(Signal::SIGINT),
        Some(()) = signals.term.recv() => Err(Signal::SIGTERM),
        built = &mut build => Ok(built),
    };
    match first {
        Err(signal) => {
            tracing::info!(event = "stopping", signal = signal.as_str(), "a signal stops the run during its build");
            // Stopped, not dropped: the build task ends and deletes its staging directory before the directory goes.
            stop.send_replace(Some(signal.as_str()));
            match build.await {
                Ok(_) => tracing::info!(event = "build_stopped", "the build had ended before the stop"),
                Err(error) => tracing::info!(event = "build_stopped", error = %error_text(&error), "the build stopped"),
            }
            return Ok(signal_outcome(signal));
        }
        Ok(Err(failure)) => return Ok(build_command::render_failure(false, &failure)),
        Ok(Ok(report)) => eprint!("{}", build_command::render_report(&build_args, &report).stderr),
    }
    // A signal that came after the build and before this point is not lost: it stops the run, and no Playwright starts.
    // One that comes after this point is handled as a signal of the run of Playwright, below.
    if let Some(signal) = pending(signals).await {
        tracing::info!(event = "stopping", signal = signal.as_str(), "a signal stops the run before Playwright starts");
        return Ok(signal_outcome(signal));
    }
    let mut command = tokio::process::Command::new(playwright);
    // FERROBASE_PREBUILT_APP names the app of the build (`app` is a realpath), so that the fixture refuses to start
    // another app on it.
    command
        .arg("test")
        .args(arguments)
        .env("FERROBASE_BIN", binary)
        .env("FERROBASE_APP", app)
        .env("FERROBASE_PREBUILT", &web)
        .env("FERROBASE_PREBUILT_APP", app);
    // Ruling 25: the engine runs on UTC, and Playwright gets the TZ of the caller (none when the caller had none).
    match crate::utc_zone::caller_zone() {
        Some(zone) => command.env("TZ", zone),
        None => command.env_remove("TZ"),
    };
    command.env_remove(crate::utc_zone::CALLER_ZONE_ENV);
    let mut child = command.spawn().with_context(|| format!("cannot start {}", playwright.display()))?;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.context("cannot wait for the end of Playwright")?,
            Some(()) = signals.term.recv() => {
                forward_term(child.id());
            }
            Some(()) = signals.int.recv() => {
                tracing::info!(
                    event = "sigint",
                    "SIGINT: ferrobase sends no signal and waits for Playwright (a Ctrl-C of a terminal reaches Playwright too)"
                );
            }
        }
    };
    Ok(Outcome { code: exit_code(status), stdout: String::new(), stderr: String::new() })
}

/// Sends SIGTERM to the child `pid` (`None`: the child has been waited for already, so there is no process to stop).
fn forward_term(pid: Option<u32>) {
    let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) else { return };
    // The success line comes after the call: its reader knows that the signal is at Playwright (a test depends on it).
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), Signal::SIGTERM) {
        Ok(()) => tracing::info!(event = "sigterm", "SIGTERM: sent to Playwright; ferrobase waits for Playwright"),
        Err(error) => tracing::warn!(error = %error, "cannot send SIGTERM to Playwright"),
    }
}

/// The signal that has come and is not taken yet, if one has: a poll of both streams that does not wait.
async fn pending(signals: &mut Signals) -> Option<Signal> {
    tokio::select! {
        biased;
        Some(()) = signals.int.recv() => Some(Signal::SIGINT),
        Some(()) = signals.term.recv() => Some(Signal::SIGTERM),
        () = std::future::ready(()) => None,
    }
}

/// The outcome of a run that `signal` stopped before Playwright ran.
fn signal_outcome(signal: Signal) -> Outcome {
    Outcome { code: signal_code(signal as i32), stdout: String::new(), stderr: String::new() }
}

/// The first code of a build error, as the first word of the log field.
fn error_text(failure: &build_command::BuildFailure) -> String {
    failure.errors.first().map_or_else(|| "build_failed".to_string(), |error| error.code.clone())
}

/// The exit code of `status`: the code of the process, or 128 + the number of the signal that ended it.
fn exit_code(status: ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt as _;
    match (status.code(), status.signal()) {
        (Some(code), _) => u8::try_from(code).unwrap_or(1),
        (None, Some(number)) => signal_code(number),
        (None, None) => 1,
    }
}

/// 128 + `number`, the code of a shell for a death by that signal. A number, not a [`Signal`]: the number of a death
/// comes from the system, and it can be a signal that `Signal` does not name (a real-time signal).
fn signal_code(number: i32) -> u8 {
    u8::try_from(number.saturating_add(128)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use super::exit_code;

    #[test]
    fn the_exit_code_is_the_code_or_128_and_the_signal() {
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(7 << 8)), 7);
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(0)), 0);
        // A death by SIGTERM (15) and by SIGKILL (9): the raw status is the signal number.
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(15)), 143);
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(9)), 137);
    }
}
