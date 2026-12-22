//! The harness of the tests of the binary `ferrobase dev`: a copy of `e2e/fixture-dev`, the command, and the running
//! process with its stdout read as event lines and its stderr read into a buffer. Each wait is on a line;
//! `HANG_GUARD` is a failure, not a wait.
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread::JoinHandle,
};

use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::Value;

use super::common::{EXAMPLE, copy_dir, ferrobase};

/// The fixture app of `ferrobase dev`.
pub const DEV_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../e2e/fixture-dev");

/// A copy of the dev fixture in `<dir>/app` and the path of an empty data directory `<dir>/data`; the copy's
/// `node_modules` has a link to each entry of the example's, and `tailwindcss` of the uniwind fixture of the build crate
/// (the stylesheet of the fixture has Tailwind). Returns the directory, the app (canonical) and the data directory.
pub fn dev_copy() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    copy_dir(Path::new(DEV_FIXTURE), &app);
    let modules = app.join("node_modules");
    // A fixture that was installed for the e2e runs has its own `node_modules`; the copy links the example's.
    if modules.exists() {
        std::fs::remove_dir_all(&modules).unwrap();
    }
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(Path::new(EXAMPLE).join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    let tailwind = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests/fixture-uniwind/node_modules/tailwindcss");
    std::os::unix::fs::symlink(tailwind.canonicalize().unwrap(), modules.join("tailwindcss")).unwrap();
    let app = app.canonicalize().unwrap();
    let data = dir.path().join("data");
    (dir, app, data)
}

/// `ferrobase dev` of `app` on `data`, port 0. A client signs in as with `serve` (`common::token_for`).
pub fn dev_command(app: &Path, data: &Path) -> Command {
    ferrobase(&["dev", "--app", app.to_str().unwrap(), "--data", data.to_str().unwrap(), "--port", "0"])
}

/// The lines of stderr, and a signal for each new line.
type StderrLines = Arc<(Mutex<Vec<String>>, Condvar)>;

/// A running `ferrobase dev`; dropping it stops the process.
pub struct DevServer {
    pub child: Child,
    pub url: String,
    /// The `ready` line.
    pub ready: Value,
    /// The lines of stdout, from a thread that reads them (a channel, so that a wait can fail at `HANG_GUARD`).
    lines: mpsc::Receiver<String>,
    stderr: StderrLines,
    stderr_reader: Option<JoinHandle<()>>,
}

impl DevServer {
    pub fn port(&self) -> u16 {
        self.url.rsplit(':').next().unwrap().parse().unwrap()
    }

    /// The next line of stdout, as JSON.
    pub fn next_event(&mut self) -> Value {
        let line = match self.lines.recv_timeout(HANG_GUARD) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("no event line within the hang guard; stderr:\n{}", self.stderr_now().join("\n"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("stdout ended with no event line; stderr:\n{}", self.stderr_now().join("\n"))
            }
        };
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not a JSON line: {line:?}"))
    }

    /// The lines of stderr that the reader has now.
    pub fn stderr_now(&self) -> Vec<String> {
        self.stderr.0.lock().unwrap().clone()
    }

    /// Waits until a line of stderr satisfies `wanted`.
    pub fn wait_stderr(&self, wanted: impl Fn(&str) -> bool) {
        let (lines, changed) = &*self.stderr;
        let guard = lines.lock().unwrap();
        let (guard, timeout) = changed.wait_timeout_while(guard, HANG_GUARD, |lines| !lines.iter().any(|line| wanted(line))).unwrap();
        assert!(!timeout.timed_out(), "no such line of stderr within the hang guard:\n{}", guard.join("\n"));
    }

    /// Waits for the end of the process (its stdout ends; the lines before the end are dropped) and gives its status.
    pub fn wait_exit(&mut self) -> ExitStatus {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let _ = self.child.kill();
                    panic!("the process did not end within the hang guard; stderr:\n{}", self.stderr_now().join("\n"))
                }
            }
        }
        self.child.wait().unwrap()
    }

    /// Kills the process and gives each line of its stderr (the reader ends at the end of the pipe).
    pub fn stop(mut self) -> Vec<String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.stderr_reader.take() {
            reader.join().unwrap();
        }
        self.stderr_now()
    }
}

impl Drop for DevServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts `command` (a `ferrobase dev`) and waits for its first line, which must be `ready`.
pub fn start_dev_command(command: Command) -> DevServer {
    let mut server = spawn_dev_command(command);
    let ready = server.next_event();
    assert_eq!(ready["event"], "ready", "{ready}");
    server.url = ready["url"].as_str().unwrap().to_string();
    server.ready = ready;
    server
}

/// Starts `command` (a `ferrobase dev`) and does not wait for a line: `url` is empty and `ready` is null.
pub fn spawn_dev_command(mut command: Command) -> DevServer {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, lines) = mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let stderr: StderrLines = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let shared = stderr.clone();
    let pipe = child.stderr.take().unwrap();
    let stderr_reader = ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            shared.0.lock().unwrap().push(line);
            shared.1.notify_all();
        }
    });
    DevServer { child, url: String::new(), ready: Value::Null, lines, stderr, stderr_reader: Some(stderr_reader) }
}

/// Starts `ferrobase dev` of `app` on `data` with the arguments `more`, and waits for its ready line.
pub fn start_dev(app: &Path, data: &Path, more: &[&str]) -> DevServer {
    let mut command = dev_command(app, data);
    command.args(more);
    start_dev_command(command)
}
