//! The helpers of the tests that run the real binary: the command with an empty `PATH`, a server on
//! the example app or on a copy of it, and the copy.
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::OnceLock,
};

use ferrobase_sync::test_support::test_id;

pub const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

/// A running server; dropping it stops the process.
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
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

/// The public URL of the test servers: the port is 0, so the URL has none. A local origin, which the sync server
/// lets in anyway.
pub const PUBLIC_URL: &str = "http://localhost";

/// `serve` of `app` on `data`, port 0, with the public URL `public_url`, the insecure flag and the dev users.
pub fn serve_command_public(app: &Path, data: &Path, public_url: &str) -> Command {
    let mut command = ferrobase(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        public_url,
        "--insecure-dev-auth",
    ]);
    command.args(dev_users());
    command
}

/// `serve` of `app` on `data`, port 0, with [`PUBLIC_URL`], the insecure flag and the dev users.
pub fn serve_command(app: &Path, data: &Path) -> Command {
    serve_command_public(app, data, PUBLIC_URL)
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
    start_command(serve_command(app, data).args(more))
}

/// Starts a `serve` command and waits for its ready line.
pub fn start_command(command: &mut Command) -> Server {
    let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    Server { child, url: ready["url"].as_str().unwrap().to_string() }
}

/// A copy of the whole example app but its `node_modules` and build output, for a test that changes a file.
pub fn example_copy() -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" {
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
