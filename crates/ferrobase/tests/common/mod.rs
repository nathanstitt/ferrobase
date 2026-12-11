//! The helpers of the tests that run the real binary: the command with an empty `PATH`, a server on
//! the example app or on a copy of it, and the copy.
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::OnceLock,
};

use ferrobase_sync::test_support::{HANG_GUARD, test_id};

pub const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

/// A running server; dropping it stops the process in order (SIGTERM), as an operator does, so that the next
/// start keeps the database id. A test that needs a stop that is not clean kills `child` itself.
pub struct Server {
    pub child: Child,
    pub url: String,
}

impl Server {
    pub fn port(&self) -> u16 {
        self.url.rsplit(':').next().unwrap().parse().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // A child that a test has waited for already: its pid can belong to another process now.
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        #[cfg(unix)]
        {
            let sent = i32::try_from(self.child.id())
                .ok()
                .map(|pid| nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM));
            if !matches!(sent, Some(Ok(()))) {
                let _ = self.child.kill();
            }
        }
        #[cfg(not(unix))]
        let _ = self.child.kill();
        if let Err(message) = wait_guarded(&mut self.child)
            && !std::thread::panicking()
        {
            panic!("{message}");
        }
    }
}

/// Waits for the end of `child`. A child that has not ended after `HANG_GUARD` (the guard of the tests of this
/// workspace) is killed, and the result is an error that says so: a change that stops SIGTERM from ending `serve`
/// fails the test run with its cause, and does not hang it. The guard is no bound on the time of a stop: a child that
/// ends, ends the wait at once, and no test asserts how long a stop took.
///
/// # Errors
///
/// The child did not end within the guard, or the wait failed.
pub fn wait_guarded(child: &mut Child) -> Result<ExitStatus, String> {
    let pid = child.id();
    let (sent, ended) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = sent.send(child.wait());
        });
        match ended.recv_timeout(HANG_GUARD) {
            Ok(Ok(status)) => Ok(status),
            Ok(Err(error)) => Err(format!("the wait for the server failed: {error}")),
            Err(_) => {
                // The stacks of each thread, before the kill: they name the step of the stop that waits.
                let stacks = thread_stacks(pid);
                // The waiting thread has not reaped the child, so the pid is still the child's. The kill ends the wait
                // of that thread, and the scope joins it.
                #[cfg(unix)]
                if let Ok(pid) = i32::try_from(pid) {
                    let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
                }
                Err(format!("the server (pid {pid}) did not end within {HANG_GUARD:?} after its stop; it was killed\nstacks:\n{stacks}"))
            }
        }
    })
}

/// The stacks of each thread of the process `pid`: `sample` on macOS; `eu-stack`, else `gdb`, on Linux. The text says
/// so when no tool ran.
fn thread_stacks(pid: u32) -> String {
    let pid = pid.to_string();
    let tools: Vec<(&str, Vec<&str>)> = if cfg!(target_os = "macos") {
        vec![("sample", vec![pid.as_str(), "1"])]
    } else {
        vec![("eu-stack", vec!["-p", pid.as_str()]), ("gdb", vec!["-batch", "-ex", "thread apply all bt", "-p", pid.as_str()])]
    };
    let mut tried = Vec::new();
    for (tool, args) in tools {
        match Command::new(tool).args(&args).stdin(Stdio::null()).output() {
            Ok(output) if output.status.success() => return String::from_utf8_lossy(&output.stdout).into_owned(),
            Ok(output) => tried.push(format!("{tool}: {}: {}", output.status, String::from_utf8_lossy(&output.stderr))),
            Err(error) => tried.push(format!("{tool}: {error}")),
        }
    }
    format!("no stacks: {}", tried.join("; "))
}

/// The no-Node proof runs the binary with a `PATH` that names one empty directory. The server needs no
/// external program, so any tool on the machine, in any directory, stays out of reach.
fn empty_path_dir() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| tempfile::tempdir().unwrap());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the PATH directory of the no-Node proof must stay empty");
    dir.path()
}

/// A command with no program on the PATH: the build inside the binary must not need Node or any other tool.
pub fn ferrobase(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(args).env_clear().env("PATH", empty_path_dir());
    command
}

/// The users that the tests act as, alice and bob by their test ids; each server start adds them with
/// `--dev-user`.
pub fn dev_users() -> [String; 4] {
    ["--dev-user".into(), test_id("alice"), "--dev-user".into(), test_id("bob")]
}

/// `serve` of `app` on `data`, port 0, with the insecure flag, the dev users, and `--test-held-limits`: no limit of a
/// hook, a call or the queue comes by real time, so that a test does not depend on the load of the machine (a `before`
/// hook of the example app has the record limit of 100 ms).
pub fn serve_command(app: &Path, data: &Path) -> Command {
    let mut command = ferrobase(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--insecure-dev-auth",
        "--test-held-limits",
    ]);
    command.args(dev_users());
    command
}

/// Runs a command that must stop with no server: a `serve` that is refused, or another command. It waits for
/// the first of two events: the end of the output on stdout (the process exited) and a ready line. A ready
/// line stops the server and fails the test with a line that says so, so a server that starts does not make
/// the test wait for an exit that never comes.
pub fn exit_output(command: &mut Command) -> Output {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    // The pipe of stderr is read on its own thread, so that a process that writes much to it never blocks.
    let stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut stdout = Vec::new();
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line).unwrap() == 0 {
            break;
        }
        let ready = serde_json::from_slice::<serde_json::Value>(&line).is_ok_and(|value| value["event"] == "ready");
        if ready {
            child.kill().unwrap();
            child.wait().unwrap();
            let stderr = stderr.join().unwrap().unwrap();
            panic!(
                "the server started (ready line {}), but the test expects it to stop with no server; it is stopped now; stderr: {}",
                String::from_utf8_lossy(&line).trim_end(),
                String::from_utf8_lossy(&stderr)
            );
        }
        stdout.extend_from_slice(&line);
    }
    let status = child.wait().unwrap();
    Output { status, stdout, stderr: stderr.join().unwrap().unwrap() }
}

/// Starts `serve` of `app` on `data` and waits for its ready line.
pub fn start_app(app: &Path, data: &Path) -> Server {
    start_app_with(app, data, &[])
}

/// Like `start_app`, with more arguments after the dev users (more `--dev-user` flags, for example).
pub fn start_app_with(app: &Path, data: &Path, more: &[&str]) -> Server {
    let mut child = serve_command(app, data).args(more).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    Server { child, url: ready["url"].as_str().unwrap().to_string() }
}

/// A copy of the whole example app but its `node_modules`, its build output and its `vite.config.ts`, for a test
/// that changes a file. Ferrobase does not read `vite.config.ts`, and with it each build of the copy (and each
/// start of a server on it) gives the warning `vite_config_ignored`.
pub fn example_copy() -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" || name == "vite.config.ts" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    // The copy needs the example's dependencies to build.
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}
