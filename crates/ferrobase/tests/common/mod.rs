//! The helpers of the tests that run the real binary: the command with an empty `PATH`, a server on
//! the example app or on a copy of it, and the copy.
use std::{
    io::{BufRead, BufReader, Read, Write as _},
    path::Path,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::OnceLock,
};

use ferrobase_sync::test_support::{HANG_GUARD, test_id};

#[allow(dead_code, reason = "only a part of the test binaries run a serve in their own process")]
pub mod in_process;

#[allow(dead_code, reason = "a part of the test binaries write the manifest of a package")]
pub mod manifest;

#[allow(dead_code, reason = "a part of the test binaries run the npm scene")]
pub mod npm_scene;

pub mod operator_scene;

pub mod raw_http;

#[allow(dead_code, reason = "only tests/seed_run.rs runs the seed command")]
pub mod seed;

#[allow(dead_code, reason = "only the tests of a shard reach its sockets")]
pub mod shard;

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
        ferrobase_log::spawn_scoped(scope, || {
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
            Ok(output) => match stacks_of(tool, &output) {
                Ok(stacks) => return stacks,
                Err(why) => tried.push(why),
            },
            Err(error) => tried.push(format!("{tool}: {error}")),
        }
    }
    format!("no stacks: {}", tried.join("; "))
}

/// The stacks in the output of the stack tool `tool`, or why it has none. `eu-stack` ends with a failure when one thread
/// ended during the sample, and its stdout still has the stacks of the others; `gdb` ends with success when it could not
/// attach, and its stdout is then empty. So the text of stdout decides, not the exit status.
pub fn stacks_of(tool: &str, output: &Output) -> Result<String, String> {
    let why = String::from_utf8_lossy(&output.stderr);
    if output.stdout.is_empty() {
        return Err(format!("{tool}: {}: {why}", output.status));
    }
    let stacks = String::from_utf8_lossy(&output.stdout);
    if output.status.success() { Ok(stacks.into_owned()) } else { Ok(format!("{stacks}\n{tool}: {}: {why}", output.status)) }
}

#[cfg(unix)]
#[test]
fn a_stack_tool_that_fails_keeps_the_stacks_it_printed() {
    use std::os::unix::process::ExitStatusExt as _;
    let output = |code: i32, stdout: &str| Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: b"tid 7: No such process".to_vec(),
    };
    let partial = stacks_of("eu-stack", &output(1, "TID 5:\n#0 main\n")).unwrap();
    assert!(partial.contains("#0 main") && partial.contains("tid 7: No such process"), "{partial}");
    // `gdb` that could not attach ends with 0 and prints nothing: the next tool, or the reason, must come.
    let none = stacks_of("gdb", &output(0, "")).unwrap_err();
    assert!(none.contains("tid 7: No such process"), "{none}");
}

/// The no-Node proof runs the binary with a `PATH` that names one empty directory. The server needs no
/// external program, so any tool on the machine, in any directory, stays out of reach.
fn empty_path_dir() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(ferrobase_testlog::private_tempdir);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the PATH directory of the no-Node proof must stay empty");
    dir.path()
}

/// A command with no program on the PATH: the build inside the binary must not need Node or any other tool. Its
/// `HOME` and `XDG_RUNTIME_DIR` are the test home of this process (the ruling after Task 20): a server and a CLI of a
/// test never use the real home, and they find each other's socket.
pub fn ferrobase(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(args).env_clear().env("PATH", empty_path_dir());
    ferrobase_auth::test_support::process_home().apply(&mut command);
    command
}

/// The binary `ferrobase-test` (the registry of the test keys, such as `probe.secret`), with the same empty `PATH` and
/// test home as [`ferrobase`].
#[allow(dead_code, reason = "only tests/config_secret_cli.rs runs the test binary")]
pub fn ferrobase_test(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase-test"));
    command.args(args).env_clear().env("PATH", empty_path_dir());
    ferrobase_auth::test_support::process_home().apply(&mut command);
    command
}

/// Starts `ferrobase-test serve` of `app` on `data` (port 0, the public URL [`PUBLIC_URL`]) and waits for its ready
/// line.
#[allow(dead_code, reason = "only tests/config_secret_cli.rs runs the test binary")]
pub fn start_test_server(app: &Path, data: &Path) -> Server {
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    start_command(&mut command)
}

/// The control token of the ready line `ready` of `ferrobase test-server`: the prefix `fbc_` and 43 characters of
/// base64url (32 random bytes).
pub fn control_token_of(ready: &serde_json::Value) -> &str {
    let token = ready["controlToken"].as_str().unwrap_or_else(|| panic!("no controlToken: {ready}"));
    assert!(token.strip_prefix("fbc_").is_some_and(|rest| rest.len() == 43), "{token}");
    token
}

/// A `POST` of the control route `path` of the `ferrobase test-server` at `url`, with the headers that its control guard
/// wants: JSON and the control token of its ready line `ready`.
pub fn control_post(url: &str, ready: &serde_json::Value, path: &str) -> ureq::Request {
    ureq::post(&format!("{url}{path}"))
        .set("Content-Type", "application/json")
        .set(ferrobase::test_server::CONTROL_HEADER, control_token_of(ready))
}

/// The public URL of the test servers: the port is 0, so the URL has none. A local origin, which the sync server
/// lets in anyway.
pub const PUBLIC_URL: &str = "http://localhost";

/// `serve` of `app` on `data`, port 0, with the public URL `public_url`.
pub fn serve_command_public(app: &Path, data: &Path, public_url: &str) -> Command {
    ferrobase(&["serve", "--app", app.to_str().unwrap(), "--data", data.to_str().unwrap(), "--port", "0", "--public-url", public_url])
}

/// `serve` of `app` on `data`, port 0, with [`PUBLIC_URL`] and `--test-held-limits`: no limit of a hook, a call or the
/// queue comes by real time, so that a test does not depend on the load of the machine (a `before` hook of the example
/// app has the record limit of 100 ms).
pub fn serve_command(app: &Path, data: &Path) -> Command {
    let mut command = serve_command_public(app, data, PUBLIC_URL);
    command.arg("--test-held-limits");
    command
}

/// `ferrobase auth <args> --data <data> --public-url <PUBLIC_URL> --json`, with `stdin` as its standard input, and its
/// JSON answer. Through the control socket while a server runs on `data`, else directly.
pub fn auth_json(data: &Path, args: &[&str], stdin: &str) -> serde_json::Value {
    let mut command = ferrobase(&["auth"]);
    command.args(args).args(["--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL, "--json"]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!("auth {args:?}: no JSON answer: {:?} {:?}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    })
}

/// The SQL of a test migration of `notes` that writes the marker row `marker` into `notes_notes`, a table the package
/// owns and the schema declares. The row needs a user for its owner: see [`seed_owner`].
#[allow(dead_code, reason = "only the backup tests write marker migrations")]
pub fn marker_migration(marker: &str) -> String {
    format!(
        "-- ferrobase migration, format 1\n-- up\nINSERT INTO notes_notes (id, owner, private, title) SELECT '{marker}', id, 0, '{marker}' FROM users LIMIT 1;\n-- down\nDELETE FROM notes_notes WHERE id = '{marker}';\n"
    )
}

/// Whether the database at `db` has the marker row `marker` that [`marker_migration`] writes.
#[allow(dead_code, reason = "only the backup tests write marker migrations")]
pub fn has_marker_row(db: &Path, marker: &str) -> bool {
    let conn = ferrobase_data::connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let count: i64 = conn.query_row("SELECT count(*) FROM notes_notes WHERE id = ?1", [marker], |row| row.get(0)).unwrap();
    count == 1
}

/// Makes one user in the database of `data`, the owner of the marker rows of [`marker_migration`]; a second call does
/// nothing.
#[allow(dead_code, reason = "only the backup tests write marker migrations")]
pub fn seed_owner(data: &Path) {
    if auth_json(data, &["token", "--user", &test_id("owner")], "")["ok"] == true {
        return;
    }
    let created = auth_json(
        data,
        &["create-user", "--id", &test_id("owner"), "--email", "owner@example.test", "--role", "member", "--password-stdin"],
        "a long password of a test user\n",
    );
    assert_eq!(created["ok"], true, "{created}");
}

/// An access token of the user with the test id of `name`, from `ferrobase auth token`. A user that `users` does not
/// hold is made first with `create-user` (email `<name>@example.test`, role `member`).
pub fn token_for(data: &Path, name: &str) -> String {
    let id = test_id(name);
    let mut answer = auth_json(data, &["token", "--user", &id], "");
    if answer["error"]["code"] == "not_found" {
        let email = format!("{name}@example.test");
        let created = auth_json(
            data,
            &["create-user", "--id", &id, "--email", &email, "--role", "member", "--password-stdin"],
            "a long password of a test user\n",
        );
        assert_eq!(created["ok"], true, "{created}");
        answer = auth_json(data, &["token", "--user", &id], "");
    }
    assert_eq!(answer["ok"], true, "{answer}");
    answer["result"]["accessToken"].as_str().unwrap().to_string()
}

/// The settings of a test of package sessions: the roles `owner, admin, member, guest`, the manager role `admin` and the
/// first role `owner`, so that `guest` is a role that a package session may have. Written to `<data>/ferrobase.toml`.
pub fn write_session_roles(data: &Path) {
    let settings = data.join("ferrobase.toml");
    let text = "[auth]\nroles = [\"owner\", \"admin\", \"member\", \"guest\"]\nmanagerRoles = [\"admin\"]\nfirstRole = \"owner\"\n";
    std::fs::write(&settings, text).unwrap();
    std::fs::set_permissions(&settings, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

/// A live demo session of `package` for a new `guest` with the test id of `name`, on the server at `url` of `data`
/// (with the roles of [`write_session_roles`]): `create-user`, `set-demo`, then the route `POST /api/<package>/start`
/// of the package starts the session. Returns the session id and the refresh token.
pub fn demo_session(url: &str, data: &Path, package: &str, name: &str) -> (String, String) {
    let id = demo_user(data, package, name);
    let body = serde_json::json!({"user": id}).to_string();
    let answer = ureq::post(&format!("{url}/api/{package}/start")).set("content-type", "application/json").send_string(&body);
    let text = answer.unwrap_or_else(|error| panic!("the start of {package}: {error}")).into_string().unwrap();
    let started: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{error}: {text}"));
    let session = started["session"]["id"].as_str().unwrap_or_else(|| panic!("no session: {started}")).to_string();
    let refresh = started["refreshToken"].as_str().unwrap_or_else(|| panic!("no refresh token: {started}")).to_string();
    (session, refresh)
}

/// A new `guest` with the test id of `name` and the demo marker of `package`, in `data` (with the roles of
/// [`write_session_roles`]): `create-user`, then `set-demo`. Returns the id.
pub fn demo_user(data: &Path, package: &str, name: &str) -> String {
    let id = test_id(name);
    let email = format!("{name}@example.test");
    let created = auth_json(
        data,
        &["create-user", "--id", &id, "--email", &email, "--role", "guest", "--password-stdin"],
        "a long password of a test user\n",
    );
    assert_eq!(created["ok"], true, "{created}");
    let marked = auth_json(data, &["set-demo", "--user", &id, "--package", package], "");
    assert_eq!(marked["ok"], true, "{marked}");
    id
}

/// The `ended_reason` of the session row `id` in the database of `data`; `None` while the session is live.
pub fn session_end(data: &Path, id: &str) -> Option<String> {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT ended_reason FROM _sessions WHERE id = ?1", [id], |row| row.get(0)).unwrap()
}

/// The status and the error code of R3 (`POST /api/auth/refresh`) of `refresh` on the server at `url`.
pub fn refresh_code(url: &str, refresh: &str) -> (u16, String) {
    let (status, value) = refresh_answer(url, refresh);
    (status, value["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// The status and the JSON body of R3 (`POST /api/auth/refresh`) of `refresh` on the server at `url`.
pub fn refresh_answer(url: &str, refresh: &str) -> (u16, serde_json::Value) {
    let body = serde_json::json!({"refreshToken": refresh}).to_string();
    let answer = ureq::post(&format!("{url}/api/auth/refresh")).set("content-type", "application/json").send_string(&body);
    let (status, text) = match answer {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(status, response)) => (status, response.into_string().unwrap()),
        Err(error) => panic!("R3: {error}"),
    };
    (status, serde_json::from_str(&text).unwrap_or_default())
}

/// A socket of the user with the test id of `name` to the server on `port` of `data`: `hello` with a token of
/// [`token_for`] and with `resume` (the `session` of an earlier `ready`, or none). Returns the client and its `ready`.
pub async fn connect_as(
    port: u16,
    data: &Path,
    name: &str,
    resume: Option<&str>,
) -> (ferrobase_sync::test_support::Client, serde_json::Value) {
    let token = token_for(data, name);
    let (client, ready) = ferrobase_sync::test_support::Client::connect_with_token_resuming(port, &token, resume).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    (client, ready)
}

/// Runs a command that must stop with no server: a `serve` that is refused, or another command. It waits for
/// the first of two events: the end of the output on stdout (the process exited) and a ready line. A ready
/// line stops the server and fails the test with a line that says so, so a server that starts does not make
/// the test wait for an exit that never comes.
pub fn exit_output(command: &mut Command) -> Output {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    // The pipe of stderr is read on its own thread, so that a process that writes much to it never blocks.
    let stderr = ferrobase_log::spawn_thread(move || {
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

/// The output of `command`, a command that ends by itself (a CLI call). Stdout and stderr are read on their own threads,
/// and the wait for the exit is [`wait_guarded`]: a command that does not end (a check that broke and now waits for
/// ever) is killed at `HANG_GUARD` and fails the test with a message, and never hangs the run.
#[allow(dead_code, reason = "only a part of the test binaries run a CLI command under the guard")]
pub fn guarded_output(command: &mut Command) -> Output {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let read = |mut pipe: Box<dyn Read + Send>| {
        ferrobase_log::spawn_thread(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    let status = wait_guarded(&mut child).unwrap_or_else(|message| panic!("the command did not end: {message}"));
    Output { status, stdout: stdout.join().unwrap().unwrap(), stderr: stderr.join().unwrap().unwrap() }
}

/// Starts `serve` of `app` on `data` and waits for its ready line.
pub fn start_app(app: &Path, data: &Path) -> Server {
    start_app_with(app, data, &[])
}

/// Like `start_app`, with more arguments (`--set` flags, for example).
pub fn start_app_with(app: &Path, data: &Path, more: &[&str]) -> Server {
    start_command(serve_command(app, data).args(more))
}

/// Starts a `serve` command and waits for its ready line.
pub fn start_command(command: &mut Command) -> Server {
    start_command_ready(command).0
}

/// As [`start_command`], and the JSON of the ready line.
pub fn start_command_ready(command: &mut Command) -> (Server, serde_json::Value) {
    let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    let url = ready["url"].as_str().unwrap().to_string();
    (Server { child, url }, ready)
}

/// A copy of the whole example app but its `node_modules`, its build output and its `vite.config.ts`, for a test
/// that changes a file. Ferrobase does not read `vite.config.ts`, and with it each build of the copy (and each
/// start of a server on it) gives the warning `vite_config_ignored`.
pub fn example_copy() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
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

/// Makes the server module `file` keep 80 MiB at its load: more than the default of `serverCode.loadedMemoryMaxMb`
/// and less than 128 MiB (G148).
pub fn keep_80_mib_at_load(file: &Path) {
    let server = std::fs::read_to_string(file).unwrap();
    std::fs::write(file, format!("{server}\n;(globalThis as any).kept = 'x'.repeat(80 << 20)\n")).unwrap();
}

/// Takes the entry of `drive` out of the slot `notes.cards` in the example copy `app`, for a test that gives `notes` a
/// manifest with no slot: the build refuses an entry to an undeclared slot (`slot_unknown`).
pub fn remove_drive_slot_entry(app: &Path) {
    let file = app.join("packages/drive/manifest.ts");
    let manifest = std::fs::read_to_string(&file).unwrap();
    let line = "        slots: { 'notes.cards': 'slots/card' },\n";
    assert!(manifest.contains(line), "the manifest of the example's drive changed: {manifest}");
    std::fs::write(&file, manifest.replace(line, "")).unwrap();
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
