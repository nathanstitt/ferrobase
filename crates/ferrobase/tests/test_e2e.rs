//! `ferrobase test e2e` (plan test-e2e, Task 9; rulings 13, 14 and 22): the real binary on a copy of the example app whose
//! `node_modules/.bin/playwright` is a stand-in script. The stand-in records its arguments, its env values and the
//! signals that it gets, prints `ready`, and then waits for a line on its stdin (the stdin of `ferrobase`, which the test
//! holds): `exit <code>` ends it with that code. No step waits for a time: each wait is on a line of the process, and
//! `HANG_GUARD` only fails a run that hangs.
use crate::common;

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::mpsc,
};

use common::{EXAMPLE, copy_dir, ferrobase, wait_guarded};
use ferrobase_sync::test_support::HANG_GUARD;
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};

/// The text of the refusal when the app project has no Playwright (ruling 13).
const INSTALL: &str = "install @playwright/test (or flashwright-test) in the app project";

/// The stand-in of Playwright. Only builtins of bash, so that the empty `PATH` of the test commands is enough. A trapped
/// signal ends the `read` with a status above 128, and the loop reads again; the end of stdin ends it with 99.
const STUB: &str = r#"#!/bin/bash
record='@RECORD@'
on_term() {
    printf 'signal=TERM\n' >> "$record"
    [ -f "$FERROBASE_PREBUILT/build.json" ] && printf 'build_at_signal=yes\n' >> "$record"
    trap - TERM
    kill -TERM $$
}
on_int() {
    printf 'signal=INT\n' >> "$record"
    echo interrupted
}
trap on_term TERM
trap on_int INT
{
    for arg in "$@"; do printf 'arg=%s\n' "$arg"; done
    printf 'bin=%s\n' "$FERROBASE_BIN"
    printf 'app=%s\n' "$FERROBASE_APP"
    printf 'prebuilt=%s\n' "$FERROBASE_PREBUILT"
    printf 'prebuilt_app=%s\n' "$FERROBASE_PREBUILT_APP"
    printf 'cwd=%s\n' "$PWD"
    printf 'tz=%s\n' "${TZ-<unset>}"
    printf 'caller_tz=%s\n' "${FERROBASE_CALLER_TZ-<unset>}"
    [ -f "$FERROBASE_PREBUILT/build.json" ] && printf 'built=yes\n'
} > "$record"
echo ready
while :; do
    if read -r command; then
        case "$command" in
            exit\ *)
                [ -f "$FERROBASE_PREBUILT/build.json" ] && printf 'build_at_exit=yes\n' >> "$record"
                exit "${command#exit }"
                ;;
        esac
    else
        [ $? -gt 128 ] || exit 99
    fi
done
"#;

/// A copy of the example app with the stand-in as `node_modules/.bin/playwright`, the file where the stand-in records,
/// and the `TMPDIR` of the command (empty at the start).
struct E2eApp {
    _root: tempfile::TempDir,
    app: PathBuf,
    record: PathBuf,
    tmp: PathBuf,
}

/// The copy of the example: its files but `node_modules`, `dist` and `vite.config.ts`, and a `node_modules` directory
/// with a link to each entry of the example's but `.bin`. With `stub`, `.bin/playwright` is the stand-in.
fn e2e_app(stub: bool) -> E2eApp {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.join(&name));
        } else {
            std::fs::copy(entry.path(), app.join(&name)).unwrap();
        }
    }
    let modules = app.join("node_modules");
    std::fs::create_dir_all(modules.join(".bin")).unwrap();
    for entry in std::fs::read_dir(Path::new(EXAMPLE).join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != ".bin" {
            std::os::unix::fs::symlink(entry.path().canonicalize().unwrap(), modules.join(entry.file_name())).unwrap();
        }
    }
    let record = root.path().join("record");
    if stub {
        use std::os::unix::fs::PermissionsExt as _;
        let script = modules.join(".bin/playwright");
        std::fs::write(&script, STUB.replace("@RECORD@", record.to_str().unwrap())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let tmp = root.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let app = app.canonicalize().unwrap();
    E2eApp { _root: root, app, record, tmp }
}

impl E2eApp {
    /// The lines of the record of the stand-in.
    fn record(&self) -> Vec<String> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_else(|error| panic!("the stand-in wrote no record ({error})"))
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The value of the record line `key=…`, of its first one.
    fn value(&self, key: &str) -> Option<String> {
        let start = format!("{key}=");
        self.record().iter().find_map(|line| line.strip_prefix(&start).map(str::to_string))
    }

    /// The names in the `TMPDIR` of the command.
    fn left(&self) -> BTreeSet<String> {
        std::fs::read_dir(&self.tmp).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }
}

/// A running `ferrobase test e2e`, with a thread for each of its stdout and stderr.
struct Run {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: mpsc::Receiver<String>,
    stderr: mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl Run {
    /// `ferrobase test e2e --app <app> [more]` with the app as its directory and `TMPDIR` the test's. With `group`, the
    /// command is the leader of a process group of its own (the group of a terminal), so that a signal to the group
    /// reaches it and its children only.
    fn start(app: &E2eApp, more: &[&str], group: bool, env: &[(&str, &str)]) -> Run {
        let mut command = ferrobase(&["test", "e2e", "--app", app.app.to_str().unwrap()]);
        command
            .args(more)
            .current_dir(&app.app)
            .env("TMPDIR", &app.tmp)
            .env("RUST_LOG", "info")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if group {
            command.process_group(0);
        }
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = lines(child.stdout.take().unwrap());
        let stderr = lines(child.stderr.take().unwrap());
        Run { child, stdin, stdout, stderr, seen: Vec::new() }
    }

    /// Waits for the stdout line `wanted`.
    fn stdout_line(&mut self, wanted: &str) {
        loop {
            match self.stdout.recv_timeout(HANG_GUARD) {
                Ok(line) if line == wanted => return,
                Ok(line) => self.seen.push(format!("stdout: {line}")),
                Err(_) => {
                    let _ = self.child.kill();
                    self.drain();
                    panic!("no stdout line {wanted:?}:\n{}", self.seen.join("\n"))
                }
            }
        }
    }

    /// Waits for a stderr line that holds `wanted`.
    fn stderr_line(&mut self, wanted: &str) {
        loop {
            match self.stderr.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    let found = line.contains(wanted);
                    self.seen.push(format!("stderr: {line}"));
                    if found {
                        return;
                    }
                }
                Err(_) => {
                    let _ = self.child.kill();
                    self.drain();
                    panic!("no stderr line with {wanted:?}:\n{}", self.seen.join("\n"))
                }
            }
        }
    }

    /// Sends a line to the stand-in.
    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(format!("{line}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn pid(&self) -> Pid {
        Pid::from_raw(i32::try_from(self.child.id()).unwrap())
    }

    /// The exit code of the command, and its output.
    fn end(mut self) -> (Option<i32>, String) {
        let status = wait_guarded(&mut self.child).unwrap();
        self.drain();
        (status.code(), self.seen.join("\n"))
    }

    fn drain(&mut self) {
        // Both threads end at the end of their pipe, after the process ended.
        self.seen.extend(self.stdout.iter().map(|line| format!("stdout: {line}")));
        self.seen.extend(self.stderr.iter().map(|line| format!("stderr: {line}")));
    }
}

fn lines(pipe: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
    let (sent, lines) = mpsc::channel();
    drop(ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if sent.send(line).is_err() {
                break;
            }
        }
    }));
    lines
}

/// Ruling 13: an app project with no `node_modules/.bin/playwright` is refused with exit 2 and the install text, before
/// any build (the `TMPDIR` stays empty).
#[test]
fn without_playwright_the_command_exits_2_with_the_install_text() {
    let app = e2e_app(false);
    let run = Run::start(&app, &[], false, &[]);
    let (code, output) = run.end();
    assert_eq!(code, Some(2), "{output}");
    assert!(output.contains(INSTALL), "{output}");
    assert!(output.contains("node_modules/.bin/playwright"), "the refusal names the path: {output}");
    assert!(!output.lines().any(|line| line.starts_with("stdout:")), "stdout is empty: {output}");
    assert_eq!(app.left(), BTreeSet::new(), "no build directory is made");
}

/// Rulings 13 and 14: Playwright runs as `playwright test <the arguments after -->`, with the binary, the app and the
/// one build in env, in the directory of the command; the build is in a private directory (0700) of `TMPDIR`; the exit
/// code is the code of Playwright; the build directory is there until Playwright ends, and gone after.
#[test]
fn playwright_gets_the_arguments_and_the_env_and_gives_its_exit_code() {
    let app = e2e_app(true);
    let mut run = Run::start(&app, &["--", "--project=one", "-g", "a b", "--"], false, &[]);
    run.stdout_line("ready");
    let args: Vec<String> = app.record().iter().filter_map(|line| line.strip_prefix("arg=").map(str::to_string)).collect();
    assert_eq!(args, ["test", "--project=one", "-g", "a b", "--"]);
    let binary = Path::new(env!("CARGO_BIN_EXE_ferrobase")).canonicalize().unwrap();
    assert_eq!(app.value("bin").map(PathBuf::from), Some(binary));
    assert_eq!(app.value("app").map(PathBuf::from), Some(app.app.clone()));
    assert_eq!(app.value("prebuilt_app").map(PathBuf::from), Some(app.app.clone()), "the realpath of --app");
    assert_eq!(app.value("cwd").map(PathBuf::from), Some(app.app.clone()));
    assert_eq!(app.value("built").as_deref(), Some("yes"), "FERROBASE_PREBUILT is a build: {:?}", app.record());
    // Ruling 25: the caller had no TZ, so Playwright has none (the engine of `ferrobase` runs on UTC), and the private
    // value of the exec does not reach it.
    assert_eq!(app.value("tz").as_deref(), Some("<unset>"), "{:?}", app.record());
    assert_eq!(app.value("caller_tz").as_deref(), Some("<unset>"), "{:?}", app.record());
    let prebuilt = PathBuf::from(app.value("prebuilt").unwrap());
    let private = prebuilt.parent().unwrap();
    assert_eq!(private.parent(), Some(app.tmp.as_path()), "the build is in TMPDIR: {}", prebuilt.display());
    let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(private).unwrap().permissions()) & 0o777;
    assert_eq!(mode, 0o700, "the build directory is private");
    run.send("exit 7");
    let (code, output) = run.end();
    assert_eq!(code, Some(7), "{output}");
    assert_eq!(app.value("build_at_exit").as_deref(), Some("yes"), "the build stays until Playwright ends: {:?}", app.record());
    assert_eq!(app.left(), BTreeSet::new(), "the build directory is removed at the exit:\n{output}");
}

/// Ruling 25: Playwright gets the TZ of the caller (here a POSIX zone that is not UTC), not the UTC of the engine.
#[test]
fn playwright_gets_the_tz_of_the_caller() {
    let zone = "NZST-12NZDT,M9.5.0,M4.1.0/3";
    let app = e2e_app(true);
    let mut run = Run::start(&app, &[], false, &[("TZ", zone)]);
    run.stdout_line("ready");
    assert_eq!(app.value("tz").as_deref(), Some(zone), "{:?}", app.record());
    assert_eq!(app.value("caller_tz").as_deref(), Some("<unset>"), "{:?}", app.record());
    run.send("exit 0");
    let (code, output) = run.end();
    assert_eq!(code, Some(0), "{output}");
}

/// Ruling 22: a SIGTERM of `ferrobase` (its pid only) goes to Playwright. The stand-in dies of it, which is the exit code
/// 128 + 15; the build directory is there at the signal and gone after.
#[test]
fn a_sigterm_goes_to_playwright_and_the_build_directory_goes() {
    let app = e2e_app(true);
    let mut run = Run::start(&app, &[], false, &[]);
    run.stdout_line("ready");
    kill(run.pid(), Signal::SIGTERM).unwrap();
    let (code, output) = run.end();
    assert_eq!(code, Some(143), "a death by SIGTERM is 128 + 15:\n{output}");
    let signals: Vec<String> = app.record().into_iter().filter(|line| line.starts_with("signal=")).collect();
    assert_eq!(signals, ["signal=TERM"], "one SIGTERM, from ferrobase:\n{output}");
    assert_eq!(app.value("build_at_signal").as_deref(), Some("yes"), "{:?}", app.record());
    assert_eq!(app.left(), BTreeSet::new(), "the build directory is removed after the SIGTERM:\n{output}");
}

/// Ruling 22: a SIGINT to the process group (as a Ctrl-C of a terminal) reaches Playwright from the terminal, and
/// `ferrobase` sends nothing more: it waits for Playwright, gives its exit code, and then removes the build directory.
#[test]
fn a_sigint_to_the_group_waits_for_playwright() {
    let app = e2e_app(true);
    let mut run = Run::start(&app, &[], true, &[]);
    run.stdout_line("ready");
    killpg(run.pid(), Signal::SIGINT).unwrap();
    run.stdout_line("interrupted");
    // The command logs the SIGINT when it has taken it; only then can a wrong signal of it have come.
    run.stderr_line("waits for Playwright");
    run.send("exit 5");
    let (code, output) = run.end();
    assert_eq!(code, Some(5), "the exit code of Playwright, after the SIGINT:\n{output}");
    // The stand-in prints `interrupted` at each SIGINT that it takes: one, from the group, until its exit.
    let interrupted = output.lines().filter(|line| *line == "stdout: interrupted").count();
    assert_eq!(interrupted, 0, "the line of the one SIGINT was read above, and no second one came:\n{output}");
    let signals: Vec<String> = app.record().into_iter().filter(|line| line.starts_with("signal=")).collect();
    assert_eq!(signals, ["signal=INT"], "the SIGINT of the group only; ferrobase sends no signal:\n{output}");
    assert_eq!(app.value("build_at_exit").as_deref(), Some("yes"), "the build stays until Playwright ends: {:?}", app.record());
    assert_eq!(app.left(), BTreeSet::new(), "the build directory is removed after Playwright ended:\n{output}");
}

/// A signal during the build (a test hook holds the evaluation of a schema in it): to the group with `group`, else to the
/// pid. It stops the build in order, starts no Playwright, removes the build directory, and the exit code is `code`.
fn a_signal_during_the_build(signal: Signal, group: bool, code: i32) {
    let app = e2e_app(true);
    let mut run = Run::start(&app, &[], group, &[("FERROBASE_TEST_HOLD_SCHEMA_EVALUATION", "1")]);
    run.stderr_line("test hook: the schema evaluation is held");
    let left = app.left();
    // The whole set: exactly one name, and it is the build directory of the run.
    let build: Vec<bool> = left.iter().map(|name| name.starts_with("ferrobase-e2e-build-")).collect();
    assert_eq!(build, [true], "the build directory alone is there during the build: {left:?}");
    if group {
        killpg(run.pid(), signal).unwrap();
    } else {
        kill(run.pid(), signal).unwrap();
    }
    let (exit, output) = run.end();
    assert_eq!(exit, Some(code), "{output}");
    assert!(!app.record.exists(), "no Playwright ran:\n{output}");
    assert_eq!(app.left(), BTreeSet::new(), "the build directory is removed after the stop of the build:\n{output}");
}

/// Ruling 14: a SIGINT to the group during the build; the exit code is 128 + 2.
#[test]
fn a_sigint_during_the_build_removes_the_build_directory() {
    a_signal_during_the_build(Signal::SIGINT, true, 130);
}

/// Ruling 14: a SIGTERM of the pid during the build; the exit code is 128 + 15.
#[test]
fn a_sigterm_during_the_build_removes_the_build_directory() {
    a_signal_during_the_build(Signal::SIGTERM, false, 143);
}
